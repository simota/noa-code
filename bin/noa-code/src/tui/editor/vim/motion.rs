use std::ops::Range;

use super::VimKey;
use crate::tui::editor::Editor;

impl Editor {
    pub(super) fn vim_clamp_cursor(&mut self) {
        let end = self.line_end();
        if self.cursor == end && end > self.line_start() {
            self.left();
        }
    }

    pub(super) fn vim_move_to(&mut self, target: usize) {
        let forward = target >= self.cursor;
        self.cursor = target;
        self.snap_to_chip(forward);
        self.vim_clamp_cursor();
    }

    pub(super) fn vim_char_range(&self, count: usize) -> Range<usize> {
        let mut end = self.cursor;
        let line_end = self.line_end();
        for _ in 0..count.min(line_end - self.cursor) {
            end = self.vim_inclusive_end(end);
            if end >= line_end {
                break;
            }
        }
        self.cursor..end
    }

    pub(super) fn vim_inclusive_end(&self, cursor: usize) -> usize {
        self.chip_ranges()
            .find(|range| range.contains(&cursor))
            .map_or((cursor + 1).min(self.text.len()), |range| range.end)
    }

    pub(super) fn vim_first_non_blank(&self, start: usize, end: usize) -> usize {
        self.text[start..end]
            .iter()
            .position(|ch| !ch.is_whitespace())
            .map_or(start, |offset| start + offset)
    }

    pub(super) fn vim_motion(&self, key: char, count: usize) -> Option<(usize, bool)> {
        let cursor = self.cursor;
        let start = self.line_start();
        let end = self.line_end();
        Some(match key {
            'h' => (cursor.saturating_sub(count).max(start), false),
            'l' | ' ' => (self.vim_char_range(count).end, false),
            '0' => (start, false),
            '^' => (self.vim_first_non_blank(start, end), false),
            '$' => (self.line_end_at(self.vim_following_line(count - 1)), false),
            'G' => (self.line_start_at(self.text.len()), false),
            'w' | 'e' | 'b' | 'W' | 'E' | 'B' => {
                (self.vim_word(key, count, cursor), matches!(key, 'e' | 'E'))
            }
            '%' => (self.vim_bracket()?, true),
            _ => return None,
        })
    }

    pub(super) fn vim_word(&self, key: char, count: usize, mut index: usize) -> usize {
        let text = &self.text;
        let class = |index| self.vim_word_class(index, key.is_ascii_uppercase());
        for _ in 0..count.min(text.len()) {
            match key.to_ascii_lowercase() {
                'w' => {
                    let current = class(index);
                    while index < text.len() && class(index) == current {
                        index += 1;
                    }
                    while index < text.len() && class(index) == 0 {
                        index += 1;
                    }
                }
                'e' => {
                    index = (index + 1).min(text.len());
                    while index < text.len() && class(index) == 0 {
                        index += 1;
                    }
                    while index + 1 < text.len() && class(index + 1) == class(index) {
                        index += 1;
                    }
                }
                'b' if index > 0 => {
                    index -= 1;
                    while index > 0 && class(index) == 0 {
                        index -= 1;
                    }
                    while index > 0 && class(index - 1) == class(index) {
                        index -= 1;
                    }
                }
                _ => break,
            }
            if index == 0 || index == text.len() {
                break;
            }
        }
        index
    }

    pub(super) fn vim_following_line(&self, count: usize) -> usize {
        let mut index = self.cursor;
        for _ in 0..count.min(self.text.len()) {
            let end = self.line_end_at(index);
            if end == self.text.len() {
                break;
            }
            index = end + 1;
        }
        index
    }

    pub(super) fn vim_word_class(&self, index: usize, broad: bool) -> u8 {
        match self.text.get(index) {
            None => 0,
            Some(_) if self.vim_is_chip(index) => 1,
            Some(ch) if ch.is_whitespace() => 0,
            Some(ch) if broad || ch.is_alphanumeric() || *ch == '_' => 1,
            _ => 2,
        }
    }

    pub(super) fn vim_is_chip(&self, index: usize) -> bool {
        self.chip_ranges().any(|chip| chip.contains(&index))
    }

    pub(super) fn vim_word_run(&self, index: usize, broad: bool) -> Range<usize> {
        let class = self.vim_word_class(index, broad);
        let start = (0..index)
            .rev()
            .find(|&at| self.vim_word_class(at, broad) != class)
            .map_or(0, |at| at + 1);
        let end = (index..self.text.len())
            .find(|&at| self.vim_word_class(at, broad) != class)
            .unwrap_or(self.text.len());
        start..end
    }

    pub(super) fn vim_line_range(&self, target: usize) -> Range<usize> {
        self.line_start_at(self.cursor.min(target))..self.line_end_at(self.cursor.max(target))
    }

    pub(super) fn vim_repeat_find(
        &mut self,
        key: char,
        count: usize,
        operator: Option<char>,
    ) -> VimKey {
        let Some((mut command, target)) = self.vim.last_find else {
            return VimKey::Handled;
        };
        if key == ',' {
            command = if command.is_ascii_lowercase() {
                command.to_ascii_uppercase()
            } else {
                command.to_ascii_lowercase()
            };
        }
        self.vim_find(command, target, count, operator)
    }

    pub(super) fn vim_find(
        &mut self,
        command: char,
        ch: char,
        count: usize,
        operator: Option<char>,
    ) -> VimKey {
        let cursor = self.cursor;
        let forward = command.is_ascii_lowercase();
        let found = |&index: &usize| self.text[index] == ch && !self.vim_is_chip(index);
        let target = if forward {
            ((cursor + 1)..self.line_end()).filter(found).nth(count - 1)
        } else {
            (self.line_start()..cursor)
                .rev()
                .filter(found)
                .nth(count - 1)
        };
        let Some(target) = target else {
            return VimKey::Handled;
        };
        let target = match command {
            't' => target - 1,
            'T' => target + 1,
            _ => target,
        };
        if let Some(key) = operator {
            self.vim_operate_motion(key, target, forward)
        } else {
            self.vim_move_to(target);
            VimKey::Handled
        }
    }

    fn vim_bracket(&self) -> Option<usize> {
        let bracket = |index| match self.text[index] {
            '(' => Some(('(', ')', true)),
            '[' => Some(('[', ']', true)),
            '{' => Some(('{', '}', true)),
            ')' => Some((')', '(', false)),
            ']' => Some((']', '[', false)),
            '}' => Some(('}', '{', false)),
            _ => None,
        };
        let (start, (first, last, forward)) = (self.cursor..self.line_end()).find_map(|index| {
            (!self.vim_is_chip(index))
                .then(|| bracket(index))
                .flatten()
                .map(|pair| (index, pair))
        })?;
        let mut depth = 1;
        let mut visit = |index| {
            if self.vim_is_chip(index) {
                return false;
            }
            let ch = self.text[index];
            if ch == first {
                depth += 1;
            } else if ch == last {
                depth -= 1;
            }
            depth == 0
        };
        if forward {
            ((start + 1)..self.text.len()).find(|&index| visit(index))
        } else {
            (0..start).rev().find(|&index| visit(index))
        }
    }
}
