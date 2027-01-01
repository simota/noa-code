use std::collections::VecDeque;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::OnceLock;

use noa_code_core::Image;

use super::RecallRecorder;
use super::exit_confirmation::ExitConfirmation;
use super::history_search::{self, SessionHistory};

mod cursor;
mod editing;
mod external_editor;
mod history;
mod insertion;
mod kill_ring;
mod layout;
mod queued_draft;
mod stash;
#[cfg(test)]
mod tests;
mod vim;

use editing::EditGroup;
pub(super) use external_editor::{edit_draft, edit_draft_with_reference};
use kill_ring::KillSequence;
pub(super) use layout::DraftLayout;
pub(crate) use queued_draft::{QueuedDraft, RECALL_LIMIT_NOTICE, RecallLimit};
use stash::Stash;
pub(crate) use stash::StashRecord;
pub(super) use vim::VimKey;

const MAX_DRAFT_IMAGE_BYTES: usize = 9 * 1024 * 1024;

#[derive(Clone, Default)]
struct Draft {
    text: Vec<char>,
    pasted: Vec<bool>,
    cursor: usize,
    images: Vec<ImageChip>,
    collapsed: Vec<CollapsedPaste>,
}

#[derive(Clone, Eq, PartialEq)]
struct ImageChip {
    range: Range<usize>,
    image: Image,
}

#[derive(Clone)]
struct CollapsedPaste {
    range: Range<usize>,
    number: usize,
}

#[derive(Default)]
pub struct Editor {
    text: Vec<char>,
    pasted: Vec<bool>,
    cursor: usize,
    images: Vec<ImageChip>,
    next_image: usize,
    collapsed: Vec<CollapsedPaste>,
    next_paste: usize,
    history: Vec<QueuedDraft>,
    earlier_history: Vec<SessionHistory>,
    project_history: Option<Vec<QueuedDraft>>,
    history_directory: Option<PathBuf>,
    shell_commands: Vec<String>,
    project_shell_commands: OnceLock<Vec<String>>,
    selected: Option<usize>,
    saved_draft: (Draft, VecDeque<EditGroup>),
    edits: VecDeque<EditGroup>,
    kills: VecDeque<QueuedDraft>,
    kill_sequence: KillSequence,
    stash: Option<Stash>,
    transcript: Option<PathBuf>,
    recall_recorder: Option<RecallRecorder>,
    pub(super) history_search: Option<history_search::Search>,
    pub(super) exit_confirmation: ExitConfirmation,
    vim: vim::State,
}

impl Editor {
    pub fn new(history: Vec<String>) -> Self {
        Self {
            history: history.into_iter().map(QueuedDraft::plain).collect(),
            ..Self::default()
        }
    }

    pub(super) fn with_session_history(history: Vec<QueuedDraft>) -> Self {
        let mut editor = Self::default();
        editor.set_session_history(history);
        editor
    }

    pub(super) fn set_session_history(&mut self, history: Vec<QueuedDraft>) {
        self.history = history;
        self.history
            .dedup_by(|newer, older| newer.same_history_entry(older));
    }

    pub fn text(&self) -> &[char] {
        &self.text
    }

    pub fn at_end(&self) -> bool {
        self.cursor == self.text.len()
    }

    pub(super) fn is_shell_draft(&self) -> bool {
        self.text.iter().find(|ch| !ch.is_whitespace()) == Some(&'!')
    }

    pub(super) fn cursor(&self) -> usize {
        self.cursor
    }

    pub(super) fn has_images(&self) -> bool {
        !self.images.is_empty()
    }

    fn image_bytes_of<'a>(images: impl Iterator<Item = &'a ImageChip>) -> usize {
        images.map(|chip| chip.image.base64().len()).sum()
    }

    pub(super) fn image_bytes(&self) -> usize {
        Self::image_bytes_of(self.images.iter())
    }

    fn draft(&self) -> Draft {
        Draft {
            text: self.text.clone(),
            pasted: self.pasted.clone(),
            cursor: self.cursor,
            images: self.images.clone(),
            collapsed: self.collapsed.clone(),
        }
    }

    fn restore(&mut self, draft: Draft) {
        self.vim.forget_insertion();
        self.kill_sequence = KillSequence::None;
        self.text = draft.text;
        self.pasted = draft.pasted;
        self.cursor = draft.cursor;
        self.images = draft.images;
        self.collapsed = draft.collapsed;
        self.advance_chip_sequences();
    }

    fn advance_chip_sequences(&mut self) {
        if let Some(last) = self.image_numbers().into_iter().max() {
            self.next_image = self.next_image.max(last);
        }
        if let Some(last) = self.collapsed.iter().map(|paste| paste.number).max() {
            self.next_paste = self.next_paste.max(last);
        }
    }

    pub fn clear(&mut self) {
        self.vim.clear_draft();
        self.kill_sequence = KillSequence::None;
        self.text.clear();
        self.pasted.clear();
        self.images.clear();
        self.collapsed.clear();
        self.cursor = 0;
        self.edits.clear();
        self.reset_recall();
    }

    pub fn take(&mut self) -> String {
        let value: String = self.text.iter().collect();
        self.clear();
        value
    }

    pub(super) fn take_queued(&mut self) -> QueuedDraft {
        let text = self.text.iter().collect();
        let pasted = std::mem::take(&mut self.pasted);
        let images = std::mem::take(&mut self.images);
        let collapsed = std::mem::take(&mut self.collapsed);
        self.clear();
        QueuedDraft {
            text,
            command_binding: false,
            pasted,
            cursor: None,
            images,
            collapsed,
            saved_clipboard: None,
            diff: None,
            ide_selection: Default::default(),
        }
    }

    pub(super) fn clipboard_draft(&self) -> Option<QueuedDraft> {
        self.has_images().then(|| QueuedDraft {
            pasted: self.pasted.clone(),
            images: self.images.clone(),
            ..QueuedDraft::plain(self.text.iter().collect())
        })
    }
}
