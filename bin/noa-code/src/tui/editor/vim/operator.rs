use std::ops::Range;
use std::time::Instant;

use super::{Mode, Pending, VimKey};
use crate::tui::editor::{Editor, QueuedDraft};

impl Editor {
    pub(super) fn vim_operator_key(&mut self, key: char, motion: char, count: usize) -> VimKey {
        let count = count.min(self.text.len().saturating_add(1));
        match motion {
            ch if ch == key => self.vim_operate(
                key,
                self.vim_line_range(self.vim_following_line(count - 1)),
                true,
            ),
            'j' => self.vim_operate(
                key,
                self.vim_line_range(self.vim_following_line(count)),
                true,
            ),
            'k' => {
                let mut target = self.line_start();
                for _ in 0..count {
                    if target == 0 {
                        break;
                    }
                    target = self.line_start_at(target - 1);
                }
                self.vim_operate(key, self.vim_line_range(target), true)
            }
            'G' => self.vim_operate(key, self.vim_line_range(self.text.len()), true),
            'g' => {
                self.vim.pending = Pending::OperatorG(key);
                VimKey::Handled
            }
            'f' | 'F' | 't' | 'T' => {
                self.vim.pending = Pending::Find {
                    key: motion,
                    count,
                    operator: Some(key),
                };
                VimKey::Handled
            }
            ';' | ',' => self.vim_repeat_find(motion, count, Some(key)),
            'i' | 'a' => {
                self.vim.pending = Pending::TextObject {
                    around: motion == 'a',
                    operator: Some(key),
                    count,
                };
                VimKey::Handled
            }
            'w' | 'W'
                if key == 'c'
                    && self
                        .text
                        .get(self.cursor)
                        .is_some_and(|ch| !ch.is_whitespace()) =>
            {
                let first_end = self.vim_word_run(self.cursor, motion == 'W').end - 1;
                let end =
                    self.vim_word(if motion == 'w' { 'e' } else { 'E' }, count - 1, first_end);
                self.vim_operate(key, self.cursor..self.vim_inclusive_end(end), false)
            }
            _ => {
                if let Some((target, inclusive)) = self.vim_motion(motion, count) {
                    self.vim_operate_motion(key, target, inclusive)
                } else {
                    VimKey::Handled
                }
            }
        }
    }

    pub(super) fn vim_operate_motion(
        &mut self,
        key: char,
        target: usize,
        inclusive: bool,
    ) -> VimKey {
        let start = target.min(self.cursor);
        let end = target.max(self.cursor);
        self.vim_operate(
            key,
            start..if inclusive {
                self.vim_inclusive_end(end)
            } else {
                end
            },
            false,
        )
    }

    pub(super) fn vim_operate(&mut self, key: char, range: Range<usize>, lines: bool) -> VimKey {
        let range = self.with_chip_boundaries(range);
        if !range.is_empty() || lines {
            self.vim.register = Some((self.copy_draft(range.clone()), lines));
        }
        self.vim.mode = Mode::Normal;
        self.close_edit_group();
        let cursor = range.start;
        if key != 'y' {
            let end = range.end;
            let deletion = if lines && key == 'd' && end < self.text.len() {
                cursor..end + 1
            } else if lines && key == 'd' && cursor > 0 {
                cursor - 1..end
            } else {
                range
            };
            let start = deletion.start;
            self.replace(deletion, Vec::new(), false, None);
            self.cursor = start;
        } else {
            self.cursor = cursor;
        }
        if key == 'c' {
            self.vim.mode = Mode::Insert;
        } else {
            self.vim_clamp_cursor();
        }
        VimKey::Handled
    }

    pub(super) fn vim_paste(
        &mut self,
        ch: char,
        selection: Option<Range<usize>>,
        count: usize,
    ) -> VimKey {
        let Some((unit, linewise)) = self.vim.register.clone() else {
            return VimKey::Handled;
        };
        let image_bytes = unit
            .images
            .iter()
            .map(|chip| chip.image.base64().len())
            .sum::<usize>();
        if image_bytes.saturating_mul(count) > crate::tui::editor::MAX_DRAFT_IMAGE_BYTES {
            return VimKey::Error("Clipboard images are too large for one prompt.");
        }
        let mut text = unit.clone();
        let additional = unit
            .text
            .len()
            .saturating_add(usize::from(linewise))
            .saturating_mul(count - 1);
        if text.text.try_reserve(additional).is_err()
            || text.pasted.try_reserve(additional).is_err()
        {
            return VimKey::Error("The Vim register paste is too large.");
        }
        let newline = || QueuedDraft {
            pasted: vec![false],
            ..QueuedDraft::plain("\n".to_owned())
        };
        for _ in 1..count {
            if linewise {
                text = text.join_cut(newline());
            }
            text = text.join_cut(unit.clone());
        }
        let range = if let Some(range) = selection {
            range
        } else if linewise && !self.text.is_empty() {
            if ch == 'P' {
                let cursor = self.line_start();
                text = text.join_cut(newline());
                cursor..cursor
            } else {
                let end = self.line_end();
                let cursor = if end < self.text.len() {
                    text = text.join_cut(newline());
                    end + 1
                } else {
                    text = newline().join_cut(text);
                    end
                };
                cursor..cursor
            }
        } else {
            let cursor = if ch == 'p' {
                self.vim_char_range(1).end
            } else {
                self.cursor
            };
            cursor..cursor
        };
        let start = range.start;
        if let Err(error) = self.yank(text, range) {
            return VimKey::Error(error);
        }
        self.vim.mode = Mode::Normal;
        if linewise {
            self.cursor = if self.text.get(start) == Some(&'\n') {
                start + 1
            } else {
                start
            };
        } else if self.cursor > start {
            self.left();
        }
        self.vim_clamp_cursor();
        VimKey::Handled
    }

    pub(super) fn vim_visual_key(&mut self, ch: char, count: usize) -> VimKey {
        let Mode::Visual { anchor, lines } = self.vim.mode else {
            unreachable!()
        };
        let range = self.vim_visual_range().expect("visual selection");
        match ch {
            'x' | 'd' | 'c' | 's' | 'y' => {
                return self.vim_operate(
                    match ch {
                        'x' => 'd',
                        's' => 'c',
                        other => other,
                    },
                    range,
                    lines,
                );
            }
            'p' | 'P' => return self.vim_paste(ch, Some(range), count),
            'i' | 'a' => {
                self.vim.pending = Pending::TextObject {
                    around: ch == 'a',
                    operator: None,
                    count,
                }
            }
            'r' => self.vim.pending = Pending::Replace(1),
            'o' => {
                self.vim.mode = Mode::Visual {
                    anchor: self.cursor,
                    lines,
                };
                self.cursor = anchor.min(self.text.len());
            }
            '~' | 'u' | 'U' => {
                let text = self.text[range.clone()]
                    .iter()
                    .flat_map(|&c| {
                        if ch == 'U' || ch == '~' && c.is_lowercase() {
                            c.to_uppercase().collect::<Vec<_>>()
                        } else {
                            c.to_lowercase().collect()
                        }
                    })
                    .collect();
                self.vim_replace(range, text);
            }
            '>' | '<' => {
                self.vim_indent(self.vim_line_range(anchor.min(self.text.len())), ch == '>')
            }
            'J' => self.vim_join(self.vim_line_range(anchor.min(self.text.len()))),
            _ => (),
        }
        VimKey::Handled
    }

    pub(super) fn vim_replace(&mut self, range: Range<usize>, text: Vec<char>) {
        let range = self.with_chip_boundaries(range);
        let start = range.start;
        self.replace(range, text, false, None);
        self.vim.mode = Mode::Normal;
        self.cursor = start;
        self.vim_clamp_cursor();
    }

    pub(super) fn vim_indent(&mut self, range: Range<usize>, right: bool) {
        let mut starts = vec![range.start];
        let mut start = range.start;
        loop {
            let end = self.line_end_at(start);
            if end >= range.end {
                break;
            }
            start = end + 1;
            starts.push(start);
        }
        self.close_edit_group();
        let now = Instant::now();
        for &start in starts.iter().rev() {
            if right {
                self.replace(start..start, vec![' '; 2], false, Some(now));
            } else {
                let end = start
                    + self.text[start..]
                        .iter()
                        .take(2)
                        .take_while(|&&ch| ch == ' ')
                        .count();
                self.replace(start..end, Vec::new(), false, Some(now));
            }
        }
        self.close_edit_group();
        self.vim.mode = Mode::Normal;
        self.cursor = self.vim_first_non_blank(range.start, self.line_end_at(range.start));
    }

    pub(super) fn vim_join(&mut self, range: Range<usize>) {
        let mut breaks = Vec::new();
        let mut end = self.line_end_at(range.start);
        while end < range.end {
            breaks.push(end);
            end = self.line_end_at(end + 1);
        }
        self.close_edit_group();
        let now = Instant::now();
        for &line_break in breaks.iter().rev() {
            let mut end = line_break + 1;
            while matches!(self.text.get(end), Some(' ' | '\t')) {
                end += 1;
            }
            let space = if matches!(
                self.text.get(line_break.wrapping_sub(1)),
                Some(' ' | '\t' | '\n') | None
            ) || matches!(self.text.get(end), Some('\n') | None)
            {
                Vec::new()
            } else {
                vec![' ']
            };
            self.replace(line_break..end, space, false, Some(now));
        }
        self.close_edit_group();
        self.vim.mode = Mode::Normal;
        if let Some(&first) = breaks.first() {
            self.cursor = first;
            self.vim_clamp_cursor();
        }
    }
}
