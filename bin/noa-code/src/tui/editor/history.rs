use std::path::Path;

use crossterm::event::Event;

use crate::managed_sessions::Store;
use crate::tui::RecallRecorder;
use crate::tui::history_search::{self, SessionHistory};
use crate::tui::keybindings::ChatInput;

use super::{Editor, KillSequence, QueuedDraft};

const CLEARED_DRAFT_LIMIT: usize = 10;

impl Editor {
    pub(in crate::tui) fn begin_conversation(&mut self, cwd: &Path) {
        self.archive_conversation_history(cwd);
        *self = Self {
            earlier_history: std::mem::take(&mut self.earlier_history),
            ..Self::default()
        };
    }

    pub(in crate::tui) fn archive_conversation_history(&mut self, cwd: &Path) {
        let transcript = self.transcript.take();
        let drafts: Vec<_> = self
            .history
            .drain(..)
            .rev()
            .filter(|draft| draft.cursor.is_none())
            .collect();
        if !drafts.is_empty() {
            if transcript.is_some() {
                self.earlier_history
                    .retain(|history| history.transcript != transcript);
            }
            self.earlier_history.insert(
                0,
                SessionHistory {
                    cwd: self
                        .history_directory
                        .take()
                        .unwrap_or_else(|| cwd.to_owned()),
                    transcript,
                    drafts,
                },
            );
        }
        self.reset_recall();
    }

    pub(in crate::tui) fn load_conversation_history(
        &mut self,
        state: &crate::sessions::ConversationState,
    ) {
        use crate::sessions::{HistoryTranscript, editor_history};
        self.set_session_history(editor_history(
            &state.history.0,
            state.journal.task_inputs(),
            &state.journal.recalled_prompts(),
            HistoryTranscript::Current(state.journal.path()),
        ));
        self.bind_session_journal(&state.journal);
        self.set_shell_commands(crate::shell_mode::recorded_commands(
            &state.history.0,
            state.journal.task_inputs(),
        ));
    }

    pub(in crate::tui) fn bind_session_journal(
        &mut self,
        journal: &noa_code_agent::SessionJournal,
    ) {
        self.bind_transcript(journal.path());
        self.bind_recall_recorder(Box::new(journal.recall_recorder()));
    }

    pub(in crate::tui) fn bind_recall_recorder(&mut self, record: RecallRecorder) {
        self.recall_recorder = Some(record);
    }

    pub(in crate::tui) fn bind_transcript(&mut self, transcript: Option<&Path>) {
        if self.transcript.as_deref() != transcript {
            self.transcript = transcript.map(Path::to_owned);
            self.project_history = None;
            self.selected = None;
        }
    }

    pub(in crate::tui) fn bind_history_directory(&mut self, cwd: &Path) {
        if self.history_directory.as_deref() != Some(cwd) {
            self.history_directory = Some(cwd.to_owned());
            self.project_history = None;
            self.selected = None;
        }
    }

    pub(in crate::tui) fn transcript(&self) -> Option<&Path> {
        self.transcript.as_deref()
    }

    pub fn recall(&mut self, previous: bool) -> bool {
        let next = if previous {
            Some(self.selected.map_or(0, |index| index + 1))
        } else {
            let Some(selected) = self.selected else {
                return false;
            };
            selected.checked_sub(1)
        };
        let Some(index) = next else {
            self.selected = None;
            let (draft, edits) = std::mem::take(&mut self.saved_draft);
            self.restore(draft);
            self.edits = edits;
            return true;
        };
        if let Some(draft) = self.history_entry(index) {
            if self.selected.is_none() {
                self.close_edit_group();
                self.saved_draft = (self.draft(), std::mem::take(&mut self.edits));
            }
            self.selected = Some(index);
            self.replace_from_history(&draft);
            true
        } else {
            false
        }
    }

    fn history_entry(&mut self, index: usize) -> Option<QueuedDraft> {
        let Some(older) = index.checked_sub(self.history.len()) else {
            return self.history.iter().rev().nth(index).cloned();
        };
        let cwd = self.history_directory.as_deref()?;
        let transcript = self.transcript.as_deref();
        let project = self.project_history.get_or_insert_with(|| {
            let saved =
                history_search::saved_sessions(Some(cwd), transcript, &self.earlier_history)
                    .unwrap_or_default();
            let mut drafts: Vec<_> = self
                .earlier_history
                .iter()
                .cloned()
                .chain(saved)
                .filter(|history| {
                    history.cwd == cwd
                        && (transcript.is_none() || history.transcript.as_deref() != transcript)
                })
                .flat_map(|history| history.drafts)
                .collect();
            drafts.dedup_by(|newer, older| newer.same_history_entry(older));
            if drafts
                .first()
                .zip(self.history.first())
                .is_some_and(|(saved, current)| {
                    current.cursor.is_none() && current.same_history_entry(saved)
                })
            {
                drafts.remove(0);
            }
            drafts
        });
        project.get(older).cloned()
    }

    pub(in crate::tui) fn history(&self) -> &[QueuedDraft] {
        &self.history
    }

    pub(in crate::tui) fn earlier_history(&self) -> &[SessionHistory] {
        &self.earlier_history
    }

    pub(in crate::tui) fn search_history(
        &mut self,
        cwd: &Path,
        fullscreen: bool,
        chat: &ChatInput,
    ) {
        self.history_search = Some(history_search::Search::new(self, cwd, fullscreen, chat));
    }

    pub(in crate::tui) fn history_event(
        &mut self,
        event: &Event,
        chat: &mut ChatInput,
    ) -> history_search::Action {
        let Some(mut search) = self.history_search.take() else {
            return history_search::Action::Pass;
        };
        let result = search.event(event, self, chat);
        if matches!(
            result,
            history_search::Action::Update | history_search::Action::Redraw
        ) {
            self.history_search = Some(search);
        }
        result
    }

    pub(in crate::tui) fn restore_history(&mut self, draft: &QueuedDraft) {
        self.selected = None;
        self.replace_from_history(draft);
    }

    fn replace_from_history(&mut self, draft: &QueuedDraft) {
        self.vim.forget_insertion();
        self.kill_sequence = KillSequence::None;
        let restored =
            draft
                .saved_clipboard
                .as_ref()
                .and_then(|source| match source.restore(&draft.text) {
                    Ok(restored) => Some(restored),
                    Err(error) => {
                        eprintln!(
                            "Cannot restore clipboard image: {}",
                            crate::tui::safe_text(&error.to_string())
                        );
                        None
                    }
                });
        let draft = restored.as_ref().unwrap_or(draft);
        self.text = draft.editable_chars();
        self.edits.clear();
        if draft.pasted.is_empty() {
            self.pasted.clear();
            self.pasted.resize(self.text.len(), false);
        } else {
            self.pasted.clone_from(&draft.pasted);
        }
        self.cursor = draft.cursor.unwrap_or(self.text.len());
        self.images.clone_from(&draft.images);
        self.collapsed.clone_from(&draft.collapsed);
        self.advance_chip_sequences();
    }

    pub(super) fn reset_recall(&mut self) {
        self.selected = None;
        self.saved_draft = Default::default();
        self.history_search = None;
        self.project_history = None;
    }

    pub(in crate::tui) fn remember_cleared_draft(&mut self) {
        if self
            .history
            .iter()
            .filter(|draft| draft.cursor.is_some())
            .count()
            == CLEARED_DRAFT_LIMIT
            && let Some(index) = self.history.iter().position(|draft| draft.cursor.is_some())
        {
            self.history.remove(index);
        }
        let draft = QueuedDraft {
            text: self.text.iter().collect(),
            command_binding: false,
            pasted: self.pasted.clone(),
            cursor: Some(self.cursor),
            images: self.images.clone(),
            collapsed: self.collapsed.clone(),
            saved_clipboard: None,
            diff: None,
            ide_selection: Default::default(),
        };
        self.replace_text("");
        self.reset_recall();
        self.history.push(draft);
    }

    pub(in crate::tui) fn recall_queued(&mut self, queued: Vec<QueuedDraft>) {
        if let Some(record) = &self.recall_recorder {
            let entries = queued
                .iter()
                .map(|draft| draft.text.clone())
                .collect::<Vec<_>>();
            if let Err(error) = record(&entries) {
                eprintln!(
                    "Cannot save recalled prompts: {}",
                    crate::tui::safe_text(&error.to_string())
                );
            }
        }
        let had_draft = !self.text.is_empty();
        let cursor = self.cursor;
        self.cursor = 0;
        self.reset_recall();
        let mut used = self.image_numbers();
        for (index, mut draft) in queued.into_iter().enumerate() {
            draft.fix_image_labels(&mut used, &mut self.next_image);
            if index != 0 {
                self.insert("\n");
            }
            self.insert_queued(self.cursor..self.cursor, &mut draft);
            self.history.push(draft);
        }
        if had_draft {
            self.insert("\n");
        }
        self.cursor += cursor;
        self.snap_to_chip(false);
        self.edits.clear();
    }

    pub fn remember(&mut self, task: String) {
        self.remember_draft(QueuedDraft::plain(task));
    }

    pub(in crate::tui) fn remember_draft(&mut self, mut draft: QueuedDraft) {
        if self
            .history
            .last()
            .is_none_or(|entry| entry.cursor.is_some() || !entry.same_history_entry(&draft))
        {
            draft.diff = None;
            self.history.push(draft);
            if let Some(index) = &mut self.selected {
                *index += 1;
            }
        }
    }

    pub(in crate::tui) fn remember_task(&mut self, task: &crate::tui::Task) {
        if let Some(clipboard) = &task.clipboard {
            self.remember_draft(clipboard.draft.clone());
        } else {
            self.remember(task.text.clone());
        }
    }

    pub(in crate::tui) fn set_shell_commands(&mut self, commands: Vec<String>) {
        self.shell_commands = commands;
    }

    pub(in crate::tui) fn remember_shell(&mut self, command: &str, prompt: String) {
        if self
            .shell_commands
            .last()
            .is_none_or(|last| last != command)
        {
            self.shell_commands.push(command.to_owned());
        }
        self.remember(prompt);
    }

    pub(in crate::tui) fn shell_commands(&self, cwd: Option<&Path>) -> impl Iterator<Item = &str> {
        let project = cwd.into_iter().flat_map(|cwd| {
            self.project_shell_commands.get_or_init(|| {
                Store::from_environment()
                    .and_then(|store| store.shell_commands(cwd))
                    .unwrap_or_default()
            })
        });
        self.shell_commands
            .iter()
            .rev()
            .chain(project)
            .map(String::as_str)
    }
}
