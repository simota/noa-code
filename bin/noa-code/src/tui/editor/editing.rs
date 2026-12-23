use std::ops::Range;
use std::time::{Duration, Instant};

use super::{CollapsedPaste, Editor, ImageChip, KillSequence};

const UNDO_LIMIT: usize = 100;
const UNDO_GROUP_WINDOW: Duration = Duration::from_secs(1);

struct Edit {
    pub(super) start: usize,
    inserted: usize,
    pub(super) removed: Vec<char>,
    pub(super) pasted: Vec<bool>,
    pub(super) cursor: usize,
    pub(super) images: Vec<ImageChip>,
    pub(super) collapsed: Vec<CollapsedPaste>,
}

pub(super) struct EditGroup {
    started_at: Option<Instant>,
    changes: Vec<Edit>,
}
fn retain_range(range: &mut Range<usize>, replaced: &Range<usize>, inserted: usize) -> bool {
    if range.end <= replaced.start {
        true
    } else if range.start >= replaced.end {
        *range = (range.start - replaced.len() + inserted)..(range.end - replaced.len() + inserted);
        true
    } else {
        false
    }
}
impl Editor {
    pub(super) fn input(value: &str) -> Vec<char> {
        Self::normalized_input(value, false)
    }

    pub(super) fn normalized_input(value: &str, preserve_tabs: bool) -> Vec<char> {
        let mut inserted = Vec::new();
        let mut chars = value.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\r' => {
                    chars.next_if_eq(&'\n');
                    inserted.push('\n');
                }
                '\t' if !preserve_tabs => inserted.extend([' '; 4]),
                '\t' | '\n' => inserted.push(ch),
                _ if !ch.is_control() => inserted.push(ch),
                _ => (),
            }
        }
        inserted
    }

    pub(super) fn replace(
        &mut self,
        range: Range<usize>,
        text: Vec<char>,
        pasted: bool,
        edited_at: Option<Instant>,
    ) -> &[char] {
        if text.is_empty() && range.is_empty() {
            return &[];
        }
        let range = self.with_chip_boundaries(range);
        self.vim_track_edit(&range);
        let edited_at = self.vim.replay_time().or(edited_at);
        self.kill_sequence = KillSequence::None;
        let start = range.start;
        let inserted = text.len();
        let images = self.images.clone();
        let collapsed = self.collapsed.clone();
        self.images
            .retain_mut(|chip| retain_range(&mut chip.range, &range, inserted));
        self.collapsed
            .retain_mut(|paste| retain_range(&mut paste.range, &range, inserted));
        let removed = self.text.splice(range.clone(), text).collect();
        let removed_paste = self
            .pasted
            .splice(range, std::iter::repeat_n(pasted, inserted))
            .collect();
        let cursor = std::mem::replace(&mut self.cursor, start + inserted);
        let edit = Edit {
            start,
            inserted,
            removed,
            pasted: removed_paste,
            cursor,
            images,
            collapsed,
        };
        if !self.edits.back().is_some_and(|group| {
            group
                .started_at
                .zip(edited_at)
                .is_some_and(|(start, now)| now.duration_since(start) < UNDO_GROUP_WINDOW)
        }) {
            if self.edits.len() == UNDO_LIMIT {
                self.edits.pop_front();
            }
            self.edits.push_back(EditGroup {
                started_at: edited_at,
                changes: Vec::new(),
            });
        }
        let group = &mut self.edits.back_mut().expect("edit group").changes;
        if let Some(previous) = group.last_mut()
            && previous.removed.is_empty()
            && edit.removed.is_empty()
            && previous.start + previous.inserted == edit.start
        {
            previous.inserted += edit.inserted;
            return &[];
        }
        group.push(edit);
        &group.last().expect("last edit").removed
    }

    pub(super) fn with_chip_boundaries(&self, mut range: Range<usize>) -> Range<usize> {
        for chip in self.chip_ranges() {
            if chip.start < range.end && range.start < chip.end {
                range.start = range.start.min(chip.start);
                range.end = range.end.max(chip.end);
            }
        }
        range
    }

    pub(super) fn chip_ranges(&self) -> impl Iterator<Item = &Range<usize>> {
        self.images
            .iter()
            .map(|chip| &chip.range)
            .chain(self.collapsed.iter().map(|paste| &paste.range))
    }

    pub(in crate::tui) fn undo(&mut self) {
        self.kill_sequence = KillSequence::None;
        let Some(group) = self.edits.pop_back() else {
            return;
        };
        for edit in group.changes.into_iter().rev() {
            let range = edit.start..edit.start + edit.inserted;
            self.vim_track_insertion(&range);
            self.text.splice(range.clone(), edit.removed);
            self.pasted.splice(range, edit.pasted);
            self.cursor = edit.cursor;
            self.images = edit.images;
            self.collapsed = edit.collapsed;
        }
        self.close_edit_group();
    }

    pub(super) fn close_edit_group(&mut self) {
        if self.vim.replay_time().is_none()
            && let Some(group) = self.edits.back_mut()
        {
            group.started_at = None;
        }
    }
    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.remove(self.cursor - 1..self.cursor);
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.text.len() {
            self.remove(self.cursor..self.cursor + 1);
        }
    }
    pub(super) fn remove(&mut self, range: Range<usize>) -> &[char] {
        self.replace(range, Vec::new(), false, Some(Instant::now()))
    }

    pub(in crate::tui) fn clean_submission(
        &mut self,
        slash_commands: bool,
    ) -> crate::tui::prompt_cleanup::Cleanup {
        use crate::tui::prompt_cleanup::{self, Cleanup};
        let text: String = self.text.iter().collect();
        let ranges = noa_code_tools::prompt_unicode::invisible_ranges(&text).collect::<Vec<_>>();
        if ranges.is_empty() {
            return Cleanup::Unchanged;
        }
        let cleaned = prompt_cleanup::without(&text, &ranges);
        let mut removed = ranges.iter().peekable();
        let mut cursor = self.cursor;
        let mut removed_chars = Vec::with_capacity(ranges.len());
        let pasted: Vec<_> = text
            .char_indices()
            .zip(&self.pasted)
            .enumerate()
            .filter_map(|(index, ((byte, _), &pasted))| {
                if removed.peek().is_some_and(|range| range.start == byte) {
                    removed.next();
                    removed_chars.push(index);
                    cursor -= usize::from(index < self.cursor);
                    None
                } else {
                    Some(pasted)
                }
            })
            .collect();
        let shifted = |index| index - removed_chars.partition_point(|&removed| removed < index);
        let images = self
            .images
            .iter()
            .cloned()
            .map(|mut chip| {
                chip.range = shifted(chip.range.start)..shifted(chip.range.end);
                chip
            })
            .collect();
        let collapsed = self
            .collapsed
            .iter()
            .cloned()
            .filter_map(|mut paste| {
                paste.range = shifted(paste.range.start)..shifted(paste.range.end);
                (!paste.range.is_empty()).then_some(paste)
            })
            .collect();
        self.replace(0..self.text.len(), cleaned.chars().collect(), false, None);
        self.images = images;
        self.collapsed = collapsed;
        self.pasted = pasted;
        self.cursor = cursor;
        Cleanup::for_text(&cleaned, ranges.len(), slash_commands)
    }
}
