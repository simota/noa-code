use std::collections::HashSet;
use std::ops::Range;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::queued_draft::{image_number, next_unused_number};
use super::{CollapsedPaste, Editor, QueuedDraft};

const KILL_HISTORY_LIMIT: usize = 10;

#[derive(Default)]
pub(super) enum KillSequence {
    #[default]
    None,
    Cutting,
    Yanking {
        range: Range<usize>,
        entry: usize,
    },
}

#[derive(Clone, Copy)]
enum WordDirection {
    Backward,
    Forward,
}

enum Cut {
    LineStart,
    LineEnd,
    PreviousWhitespace,
    Word(WordDirection),
}

impl Cut {
    fn shortcut(key: KeyEvent) -> Option<Self> {
        Some(match (key.code, key.modifiers) {
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => Self::LineStart,
            (KeyCode::Char('k'), KeyModifiers::CONTROL) => Self::LineEnd,
            (KeyCode::Char('w'), KeyModifiers::CONTROL) => Self::PreviousWhitespace,
            (KeyCode::Backspace, KeyModifiers::ALT | KeyModifiers::CONTROL) => {
                Self::Word(WordDirection::Backward)
            }
            (KeyCode::Char('d'), KeyModifiers::ALT) => Self::Word(WordDirection::Forward),
            _ => return None,
        })
    }
}

fn word_boundary(text: &[char], cursor: usize, direction: WordDirection) -> Option<usize> {
    let text: String = text.iter().collect();
    let cursor = text
        .char_indices()
        .nth(cursor)
        .map_or(text.len(), |(byte, _)| byte);
    let mut words = noa_code_tools::prompt_unicode::word_runs(&text);
    let boundary = match direction {
        WordDirection::Backward => words
            .take_while(|word| word.start < cursor)
            .last()
            .map(|word| word.start),
        WordDirection::Forward => words.find(|word| word.end > cursor).map(|word| word.end),
    }?;
    Some(text[..boundary].chars().count())
}
impl Editor {
    fn word_boundary(&self, direction: WordDirection) -> usize {
        let before = self
            .chip_ranges()
            .filter(|chip| chip.end <= self.cursor)
            .max_by_key(|chip| chip.end);
        let after = self
            .chip_ranges()
            .filter(|chip| chip.start >= self.cursor)
            .min_by_key(|chip| chip.start);
        let start = before.map_or(0, |chip| chip.end);
        let end = after.map_or(self.text.len(), |chip| chip.start);
        word_boundary(&self.text[start..end], self.cursor - start, direction).map_or_else(
            || match direction {
                WordDirection::Backward => before.map_or(0, |chip| chip.start),
                WordDirection::Forward => after.map_or(self.text.len(), |chip| chip.end),
            },
            |boundary| start + boundary,
        )
    }

    pub(in crate::tui) fn cut_from_line_start(&mut self) -> QueuedDraft {
        let end = self.cursor;
        let start = self.line_start();
        let start = if start == end {
            end.saturating_sub(1)
        } else {
            start
        };
        self.cut(start..end)
    }

    pub(in crate::tui) fn cut_to_line_end(&mut self) -> QueuedDraft {
        let start = self.cursor;
        let end = self.line_end();
        let end = if end == start {
            (start + 1).min(self.text.len())
        } else {
            end
        };
        self.cut(start..end)
    }

    pub(in crate::tui) fn cut_previous_word(&mut self) -> QueuedDraft {
        let before = &self.text[..self.cursor];
        let word_end = before
            .iter()
            .rposition(|ch| !ch.is_whitespace())
            .map_or(0, |index| index + 1);
        let start = before[..word_end]
            .iter()
            .rposition(|ch| ch.is_whitespace())
            .map_or(0, |index| index + 1);
        self.cut(start..self.cursor)
    }

    pub(in crate::tui) fn track_kill_sequence(&mut self, event: &Event) {
        self.vim.track_event(event);
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Release => {}
            Event::Key(key)
                if matches!(self.kill_sequence, KillSequence::Cutting)
                    && Cut::shortcut(*key).is_some() => {}
            Event::Key(key)
                if matches!(
                    (&self.kill_sequence, key.code, key.modifiers),
                    (
                        KillSequence::Yanking { .. },
                        KeyCode::Char('y'),
                        KeyModifiers::ALT
                    )
                ) => {}
            Event::Key(_) | Event::Paste(_) | Event::Mouse(_) => {
                self.kill_sequence = KillSequence::None;
            }
            _ => {}
        }
    }

    pub(super) fn control_h(&mut self, deletes_word: bool) -> bool {
        if deletes_word {
            return self.kill(Cut::Word(WordDirection::Backward));
        }
        let cursor = self.cursor;
        self.backspace();
        self.cursor != cursor
    }

    pub(in crate::tui) fn edit_readline(
        &mut self,
        key: KeyEvent,
    ) -> Option<Result<bool, &'static str>> {
        if let Some(cut) = Cut::shortcut(key) {
            return Some(Ok(self.kill(cut)));
        }
        match (key.code, key.modifiers) {
            (KeyCode::Char('h'), KeyModifiers::CONTROL) => Some(Ok(
                self.control_h(crate::tui::terminal_options::options().ctrl_h_deletes_word)
            )),
            (KeyCode::Char(which @ ('b' | 'f')), KeyModifiers::ALT) => {
                let direction = if which == 'b' {
                    WordDirection::Backward
                } else {
                    WordDirection::Forward
                };
                let next = self.word_boundary(direction);
                Some(Ok(std::mem::replace(&mut self.cursor, next) != next))
            }
            (KeyCode::Char('y'), KeyModifiers::CONTROL) => {
                self.kill_sequence = KillSequence::None;
                Some(self.yank_from_history(0, self.cursor..self.cursor))
            }
            (KeyCode::Char('y'), KeyModifiers::ALT) => {
                let result = match &self.kill_sequence {
                    KillSequence::Yanking { range, entry } if self.kills.len() > 1 => {
                        self.yank_from_history((entry + 1) % self.kills.len(), range.clone())
                    }
                    _ => Ok(false),
                };
                Some(result)
            }
            _ => None,
        }
    }

    fn kill(&mut self, cut: Cut) -> bool {
        let continuing = matches!(self.kill_sequence, KillSequence::Cutting);
        if !continuing {
            self.close_edit_group();
        }
        let removed = match cut {
            Cut::LineStart => self.cut_from_line_start(),
            Cut::LineEnd => self.cut_to_line_end(),
            Cut::PreviousWhitespace => self.cut_previous_word(),
            Cut::Word(WordDirection::Backward) => {
                self.cut(self.word_boundary(WordDirection::Backward)..self.cursor)
            }
            Cut::Word(WordDirection::Forward) => {
                self.cut(self.cursor..self.word_boundary(WordDirection::Forward))
            }
        };
        if removed.text.is_empty() {
            return false;
        }
        let removed = if continuing {
            let previous = self.kills.pop_front().expect("preceding cut");
            if matches!(cut, Cut::LineEnd | Cut::Word(WordDirection::Forward)) {
                previous.join_cut(removed)
            } else {
                removed.join_cut(previous)
            }
        } else {
            removed
        };
        self.remember_cut(removed);
        self.kill_sequence = KillSequence::Cutting;
        true
    }

    pub(in crate::tui) fn remember_cut(&mut self, draft: QueuedDraft) {
        self.kills.push_front(draft);
        self.kills.truncate(KILL_HISTORY_LIMIT);
    }

    pub(super) fn cut(&mut self, range: Range<usize>) -> QueuedDraft {
        let range = self.with_chip_boundaries(range);
        let draft = self.copy_draft(range.clone());
        if !range.is_empty() {
            self.remove(range);
        }
        draft
    }

    pub(super) fn copy_draft(&self, range: Range<usize>) -> QueuedDraft {
        if range.is_empty() {
            return QueuedDraft::plain(String::new());
        }
        QueuedDraft {
            pasted: self.pasted[range.clone()].to_vec(),
            images: self
                .images
                .iter()
                .filter(|chip| chip.range.start >= range.start && chip.range.end <= range.end)
                .cloned()
                .map(|mut chip| {
                    chip.range = (chip.range.start - range.start)..(chip.range.end - range.start);
                    chip
                })
                .collect(),
            collapsed: self
                .collapsed
                .iter()
                .filter(|paste| paste.range.start >= range.start && paste.range.end <= range.end)
                .cloned()
                .map(|mut paste| {
                    paste.range =
                        (paste.range.start - range.start)..(paste.range.end - range.start);
                    paste
                })
                .collect(),
            ..QueuedDraft::plain(self.text[range.clone()].iter().collect())
        }
    }

    fn yank_from_history(
        &mut self,
        entry: usize,
        range: Range<usize>,
    ) -> Result<bool, &'static str> {
        let Some(draft) = self.kills.get(entry).cloned() else {
            return Ok(false);
        };
        let start = range.start;
        self.yank(draft, range)?;
        self.kill_sequence = KillSequence::Yanking {
            range: start..self.cursor,
            entry,
        };
        Ok(true)
    }

    pub(super) fn yank(
        &mut self,
        mut draft: QueuedDraft,
        range: Range<usize>,
    ) -> Result<(), &'static str> {
        let remaining = self
            .images
            .iter()
            .filter(|chip| chip.range.end <= range.start || range.end <= chip.range.start);
        Self::check_image_total(
            remaining.clone(),
            draft
                .images
                .iter()
                .map(|chip| chip.image.base64().len())
                .sum(),
        )?;
        let mut used = remaining
            .filter_map(|chip| image_number(&self.text[chip.range.clone()]))
            .collect();
        draft.fix_image_labels(&mut used, &mut self.next_image);
        self.insert_queued(range, &mut draft);
        Ok(())
    }

    pub(super) fn insert_queued(&mut self, range: Range<usize>, draft: &mut QueuedDraft) {
        let start = range.start;
        self.replace(range, draft.editable_chars(), false, None);
        if !draft.pasted.is_empty() {
            self.pasted[start..self.cursor].copy_from_slice(&draft.pasted);
        }
        self.images
            .extend(draft.images.iter().cloned().map(|mut chip| {
                chip.range = (chip.range.start + start)..(chip.range.end + start);
                chip
            }));
        self.images.sort_by_key(|chip| chip.range.start);
        let mut used: HashSet<_> = self.collapsed.iter().map(|paste| paste.number).collect();
        for paste in &mut draft.collapsed {
            if !used.insert(paste.number) {
                paste.number = next_unused_number(&mut self.next_paste, &used);
                used.insert(paste.number);
            }
            self.next_paste = self.next_paste.max(paste.number);
            self.collapsed.push(CollapsedPaste {
                range: (paste.range.start + start)..(paste.range.end + start),
                number: paste.number,
            });
        }
        self.collapsed.sort_by_key(|paste| paste.range.start);
    }
}
