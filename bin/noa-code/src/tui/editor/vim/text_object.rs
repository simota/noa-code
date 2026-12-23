use std::ops::Range;

use crate::tui::editor::Editor;

impl Editor {
    pub(super) fn vim_text_object(
        &self,
        key: char,
        around: bool,
        count: usize,
    ) -> Option<Range<usize>> {
        let cursor = self.cursor;
        let (open, close) = match key {
            'w' | 'W' if cursor < self.text.len() => {
                return Some(self.vim_word_object(key == 'W', around, count));
            }
            '\'' | '"' => {
                let range = self.vim_quoted_object(key)?;
                return Some(if around {
                    range
                } else {
                    range.start + 1..range.end - 1
                });
            }
            '(' | ')' | 'b' => ('(', ')'),
            '[' | ']' => ('[', ']'),
            '{' | '}' | 'B' => ('{', '}'),
            _ => return None,
        };
        let mut openings = Vec::new();
        let mut enclosing = None;
        let mut depth = 0;
        for (index, &ch) in self.text.iter().enumerate() {
            if self.vim_is_chip(index) {
                continue;
            }
            if ch == open {
                openings.push(index);
            } else if ch == close
                && let Some(start) = openings.pop()
                && start <= cursor
                && cursor <= index
            {
                enclosing = Some(if around {
                    start..index + 1
                } else {
                    start + 1..index
                });
                depth += 1;
                if depth == count {
                    break;
                }
            }
        }
        enclosing
    }

    fn vim_word_object(&self, broad: bool, around: bool, count: usize) -> Range<usize> {
        let mut range = self.vim_word_run(self.cursor, broad);
        let class = |index| self.vim_word_class(index, broad);
        for _ in 1..count.min(self.text.len()) {
            let Some(next) = (range.end..self.text.len()).find(|&at| class(at) != 0) else {
                break;
            };
            range.end = self.vim_word_run(next, broad).end;
        }
        if around && class(self.cursor) == 0 && range.end < self.text.len() {
            range.end = self.vim_word_run(range.end, broad).end;
        } else if around && class(self.cursor) != 0 {
            let end = self.line_end_at(range.end);
            let trailing = (range.end..end).take_while(|&at| class(at) == 0).count();
            if trailing > 0 {
                range.end += trailing;
            } else {
                let start = self.line_start_at(range.start);
                range.start -= (start..range.start)
                    .rev()
                    .take_while(|&at| class(at) == 0)
                    .count();
            }
        }
        range
    }

    fn vim_quoted_object(&self, quote: char) -> Option<Range<usize>> {
        let mut escaped = false;
        let mut open = None;
        for index in self.line_start()..self.line_end() {
            if self.vim_is_chip(index) {
                continue;
            }
            let ch = self.text[index];
            if ch == quote && !escaped {
                match open.take() {
                    Some(start) if index >= self.cursor => return Some(start..index + 1),
                    Some(_) => (),
                    None => open = Some(index),
                }
            }
            escaped = ch == '\\' && !escaped;
        }
        None
    }
}
