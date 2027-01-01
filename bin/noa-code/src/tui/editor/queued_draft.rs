use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use noa_code_agent::{HANDOFF_END, HANDOFF_START, INTERRUPTED_TURN_CONTEXT};
use noa_code_core::Block;
use serde_json::{Value, json};

use crate::background_sessions;

use super::{CollapsedPaste, Editor, ImageChip, MAX_DRAFT_IMAGE_BYTES};

pub(crate) const RECALL_LIMIT_NOTICE: &str =
    "Clipboard images are too large for one prompt. The rest stays queued.";

pub(crate) struct RecallLimit {
    used: usize,
    reached: bool,
}

impl RecallLimit {
    pub(crate) fn new(used: usize) -> Self {
        Self {
            used,
            reached: false,
        }
    }

    pub(crate) fn admits(&mut self, draft: Option<&QueuedDraft>) -> bool {
        let added = draft.map_or(0, QueuedDraft::image_bytes);
        self.reached |= added != 0 && self.used.saturating_add(added) > MAX_DRAFT_IMAGE_BYTES;
        if !self.reached {
            self.used += added;
        }
        !self.reached
    }

    pub(crate) fn reached(&self) -> bool {
        self.reached
    }
}

#[derive(Clone)]
pub(crate) struct QueuedDraft {
    pub text: String,
    pub(in crate::tui) command_binding: bool,
    pub(super) pasted: Vec<bool>,
    pub(super) cursor: Option<usize>,
    pub(super) images: Vec<ImageChip>,
    pub(super) collapsed: Vec<CollapsedPaste>,
    pub(super) saved_clipboard: Option<Arc<SavedClipboard>>,
    pub(in crate::tui) diff: Option<crate::review::PromptDiff>,
    pub(crate) ide_selection: crate::ide::PromptSelection,
}

#[derive(Eq, PartialEq)]
pub(super) enum SavedClipboard {
    Queued {
        transcript: Arc<Path>,
        source: noa_code_agent::RecalledClipboard,
    },
    Sent {
        transcript: Arc<Path>,
        position: usize,
        images_digest: u64,
    },
}

impl SavedClipboard {
    pub(super) fn restore(&self, text: &str) -> io::Result<QueuedDraft> {
        let draft = match self {
            Self::Queued { transcript, source } => {
                let job =
                    background_sessions::job_for_transcript(transcript)?.ok_or_else(|| {
                        io::Error::new(io::ErrorKind::NotFound, "Background session not found.")
                    })?;
                job.restore_clipboard(source)?
            }
            Self::Sent {
                transcript,
                position,
                images_digest,
            } => {
                let saved = noa_code_agent::Session::read(transcript)?;
                let draft = crate::sessions::with_task_inputs(&saved.messages, &saved.task_inputs)
                    .filter(|(message, _)| message.has_user_input())
                    .nth(position - 1)
                    .and_then(|(message, input)| {
                        let input = input.filter(|input| input.text == text)?;
                        Some(QueuedDraft::from_sent_prompt(
                            input.text.clone(),
                            &message.blocks,
                        ))
                    })
                    .filter(|draft| {
                        draft.has_images() && image_digest(&draft.images) == *images_digest
                    });
                draft.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "The saved prompt has changed.")
                })?
            }
        };
        if draft.text != text {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The recalled prompt has changed.",
            ));
        }
        Ok(draft)
    }
}

impl QueuedDraft {
    pub(crate) fn typed_plugin_install_prefix(&self) -> bool {
        let text = self.text.trim_end();
        let (_, arguments) = crate::tui::split_command(text);
        let (_, repository) = crate::tui::split_command(arguments);
        let prefix = &text[..text.len() - repository.len()];
        !self
            .pasted
            .iter()
            .take(prefix.chars().count())
            .any(|pasted| *pasted)
    }

    fn image_bytes(&self) -> usize {
        Editor::image_bytes_of(self.images.iter())
    }

    pub(super) fn editable_chars(&self) -> Vec<char> {
        if self.pasted.is_empty() {
            Editor::input(&self.text)
        } else {
            self.text.chars().collect()
        }
    }

    pub(crate) fn from_history(
        record: &noa_code_agent::RecalledPrompt,
        transcript: Option<Arc<Path>>,
    ) -> Self {
        let mut draft = Self::from_worker(&record.text);
        if let Some((source, transcript)) = record.clipboard.as_ref().zip(transcript) {
            draft.saved_clipboard = Some(Arc::new(SavedClipboard::Queued {
                transcript,
                source: source.clone(),
            }));
        }
        draft
    }

    pub(crate) fn plain(text: String) -> Self {
        Self {
            text,
            command_binding: false,
            pasted: Vec::new(),
            cursor: None,
            images: Vec::new(),
            collapsed: Vec::new(),
            saved_clipboard: None,
            diff: None,
            ide_selection: Default::default(),
        }
    }

    pub(crate) fn from_sent_prompt(text: String, blocks: &[Block]) -> Self {
        let mut draft = Self::plain(text);
        if let Some(images) = sent_image_positions(&draft.text, blocks) {
            draft.pasted.resize(draft.text.chars().count(), false);
            for chip in &images {
                draft.pasted[chip.range.clone()].fill(true);
            }
            draft.images = images;
        }
        draft
    }

    pub(crate) fn defer_sent_images(&mut self, transcript: Arc<Path>, position: usize) {
        if self.has_images() {
            self.saved_clipboard = Some(Arc::new(SavedClipboard::Sent {
                transcript,
                position,
                images_digest: image_digest(&self.images),
            }));
            self.images = Vec::new();
            self.pasted = Vec::new();
        }
    }

    pub(in crate::tui) fn command(text: String) -> Self {
        Self {
            command_binding: true,
            ..Self::plain(text)
        }
    }

    pub(in crate::tui) fn from_worker(text: &str) -> Self {
        let mut editor = Editor::default();
        editor.insert_paste(text);
        editor.take_queued()
    }

    pub(crate) fn has_images(&self) -> bool {
        !self.images.is_empty()
    }

    pub(in crate::tui) fn has_recoverable_images(&self) -> bool {
        self.has_images() || self.saved_clipboard.is_some()
    }

    pub(in crate::tui) fn join_cut(mut self, mut tail: Self) -> Self {
        let offset = self.pasted.len();
        self.text.push_str(&tail.text);
        self.pasted.append(&mut tail.pasted);
        self.images.extend(tail.images.into_iter().map(|mut chip| {
            chip.range = (offset + chip.range.start)..(offset + chip.range.end);
            chip
        }));
        self.collapsed
            .extend(tail.collapsed.into_iter().map(|mut paste| {
                paste.range = (offset + paste.range.start)..(offset + paste.range.end);
                paste
            }));
        self
    }

    pub(super) fn same_history_entry(&self, other: &Self) -> bool {
        self.text == other.text
            && self.images == other.images
            && match (
                self.saved_clipboard.as_deref(),
                other.saved_clipboard.as_deref(),
            ) {
                (
                    Some(SavedClipboard::Sent {
                        images_digest: first,
                        ..
                    }),
                    Some(SavedClipboard::Sent {
                        images_digest: second,
                        ..
                    }),
                ) => first == second,
                _ => self.saved_clipboard == other.saved_clipboard,
            }
    }

    pub(in crate::tui) fn input_blocks(&self) -> Vec<Block> {
        let mut blocks = Vec::new();
        if self.images.is_empty() {
            return blocks;
        }
        let text: Vec<_> = self.text.chars().collect();
        let mut start = 0;
        for chip in &self.images {
            let part: String = text[start..chip.range.start].iter().collect();
            if !part.trim().is_empty() {
                blocks.push(Block::Text(part));
            }
            blocks.push(Block::Image(chip.image.clone()));
            start = chip.range.end;
        }
        let tail: String = text[start..].iter().collect();
        if !tail.trim().is_empty() {
            blocks.push(Block::Text(tail));
        }
        blocks
    }

    pub(crate) fn stream_content(&self) -> Value {
        Value::Array(
            self.input_blocks()
                .into_iter()
                .map(|block| match block {
                    Block::Text(text) => json!({"type":"text","text":text}),
                    Block::Image(image) => json!({
                        "type":"image","source":{
                            "type":"base64","media_type":image.media_type(),"data":image.base64(),
                        },
                    }),
                    _ => unreachable!("clipboard content only contains text and images"),
                })
                .collect(),
        )
    }

    pub(crate) fn clipboard_layout(&self) -> Value {
        json!({
            "text":self.text,
            "ranges":self.images.iter().map(|chip| [chip.range.start, chip.range.end]).collect::<Vec<_>>(),
        })
    }

    pub(crate) fn read_clipboard_layout(layout: &Value, blocks: &[Block]) -> Option<Self> {
        let text = layout["text"].as_str()?;
        let characters = Editor::normalized_input(text, true);
        if !characters.iter().copied().eq(text.chars()) {
            return None;
        }
        let ranges = layout["ranges"].as_array()?;
        let mut draft = Self::plain(text.to_owned());
        draft.pasted = vec![true; characters.len()];
        let mut images = blocks.iter().filter_map(|block| match block {
            Block::Image(image) => Some(image),
            _ => None,
        });
        let mut end = 0;
        for pair in ranges {
            let range = image_range(pair, &characters, end)?;
            end = range.end;
            draft.images.push(ImageChip {
                range,
                image: images.next()?.clone(),
            });
        }
        (draft.has_images() && draft.input_blocks() == blocks).then_some(draft)
    }

    pub(super) fn fix_image_labels(&mut self, used: &mut HashSet<usize>, next: &mut usize) {
        if self.images.is_empty() {
            return;
        }
        let source: Vec<_> = self.text.chars().collect();
        let mut first = 0;
        let mut text = Vec::new();
        let mut pasted = Vec::new();
        let mut collapsed = self.collapsed.iter_mut().peekable();
        for chip in &mut self.images {
            let range = chip.range.clone();
            while let Some(paste) = collapsed.next_if(|paste| paste.range.start < range.start) {
                let start = text.len() + (paste.range.start - first);
                paste.range = start..start + paste.range.len();
            }
            text.extend_from_slice(&source[first..range.start]);
            pasted.extend_from_slice(&self.pasted[first..range.start]);
            let number = image_number(&source[range.clone()]).expect("image label");
            let start = text.len();
            if used.insert(number) {
                *next = (*next).max(number);
                text.extend_from_slice(&source[range.clone()]);
            } else {
                let number = next_unused_number(next, used);
                used.insert(number);
                text.extend(format!("[Image #{number}]").chars());
            }
            pasted.resize(text.len(), true);
            chip.range = start..text.len();
            first = range.end;
        }
        for paste in collapsed {
            let start = text.len() + (paste.range.start - first);
            paste.range = start..start + paste.range.len();
        }
        text.extend_from_slice(&source[first..]);
        pasted.extend_from_slice(&self.pasted[first..]);
        self.text = text.into_iter().collect();
        self.pasted = pasted;
    }
}

fn image_digest(images: &[ImageChip]) -> u64 {
    let mut hash = DefaultHasher::new();
    for chip in images {
        chip.range.hash(&mut hash);
        chip.image.media_type().hash(&mut hash);
        chip.image.base64().hash(&mut hash);
    }
    hash.finish()
}

fn sent_image_positions(mut remaining: &str, blocks: &[Block]) -> Option<Vec<ImageChip>> {
    let last_image = blocks
        .iter()
        .rposition(|block| matches!(block, Block::Image(_)))?;
    let (content, suffix) = blocks.split_at(last_image + 1);
    let mut position = 0;
    let mut images = Vec::new();
    for (index, block) in content
        .iter()
        .skip_while(|block| matches!(block, Block::ModelContext(_)))
        .enumerate()
    {
        match block {
            Block::Text(text) => {
                let part = if index == 0 && !remaining.starts_with(text) {
                    without_prompt_context(text)
                } else {
                    text
                };
                remaining = remaining.strip_prefix(part)?;
                position += part.chars().count();
            }
            Block::Image(image) => {
                let candidate = remaining.trim_start();
                let (label_start, after) = candidate.split_once(']')?;
                let label = &candidate[..=label_start.len()];
                image_label_number(label)?;
                position += remaining[..remaining.len() - candidate.len()]
                    .chars()
                    .count();
                let end = position + label.len();
                images.push(ImageChip {
                    range: position..end,
                    image: image.clone(),
                });
                position = end;
                remaining = after;
            }
            _ => return None,
        }
    }
    (remaining.trim().is_empty()
        || matches!(suffix.first(), Some(Block::Text(text)) if text == remaining))
    .then_some(images)
}

fn without_prompt_context(text: &str) -> &str {
    let text = text
        .strip_prefix("<environment>\n")
        .and_then(|environment| environment.split_once("</environment>"))
        .map_or(text, |(_, rest)| rest.strip_prefix("\n\n").unwrap_or(rest));
    let text = text
        .strip_prefix(INTERRUPTED_TURN_CONTEXT)
        .map_or(text, |rest| rest.strip_prefix("\n\n").unwrap_or(rest));
    text.strip_prefix(HANDOFF_START)
        .and_then(|brief| brief.strip_suffix(HANDOFF_END))
        .map_or(text, |_| "")
}

pub(super) fn image_range(
    pair: &Value,
    text: &[char],
    previous_end: usize,
) -> Option<Range<usize>> {
    let [start, end] = pair.as_array()?.as_slice() else {
        return None;
    };
    let start = usize::try_from(start.as_u64()?).ok()?;
    let end = usize::try_from(end.as_u64()?).ok()?;
    let range = start..end;
    (start >= previous_end && image_number(text.get(range.clone())?).is_some()).then_some(range)
}

pub(super) fn image_number(chars: &[char]) -> Option<usize> {
    let label: String = chars.iter().collect();
    image_label_number(&label)
}

fn image_label_number(label: &str) -> Option<usize> {
    let number = label.strip_prefix("[Image #")?.strip_suffix(']')?;
    let value: usize = number.parse().ok()?;
    (value > 0 && value < usize::MAX && value.to_string() == number).then_some(value)
}

pub(super) fn next_unused_number(next: &mut usize, used: &HashSet<usize>) -> usize {
    loop {
        *next = next
            .checked_add(1)
            .filter(|number| *number < usize::MAX)
            .unwrap_or(1);
        if !used.contains(next) {
            return *next;
        }
    }
}
