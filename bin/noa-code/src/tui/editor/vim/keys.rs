use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::{Change, Mode, Pending, VimKey, printable};
use crate::tui::editor::{DraftLayout, Editor};

impl Editor {
    pub(super) fn vim_key_at(
        &mut self,
        key: KeyEvent,
        layout: &DraftLayout,
        now: Instant,
    ) -> VimKey {
        let mode = self.vim.mode;
        if mode == Mode::Disabled || key.kind == KeyEventKind::Release {
            return VimKey::Pass(key);
        }
        if mode == Mode::Insert {
            return self.vim_dispatch(key, layout, now);
        }
        if mode == Mode::Normal
            && matches!(self.vim.pending, Pending::None)
            && printable(key) == Some('.')
        {
            let count = std::mem::take(&mut self.vim.count);
            return self.vim_repeat_change(count, layout.width, now);
        }
        let before = self.vim.revision;
        if self.vim_count_digit(key).is_none() {
            if self.vim.command.keys.is_empty() {
                self.vim.command.selection = self.vim_selection_shape();
            }
            self.vim.command.keys.push(key);
            self.vim.command.count = self
                .vim
                .command
                .count
                .max(1)
                .saturating_mul(self.vim.count.max(1));
        }
        let result = self.vim_dispatch(key, layout, now);
        if matches!(self.vim.pending, Pending::None) && self.vim.count == 0 {
            let command = std::mem::take(&mut self.vim.command);
            let changed = self.vim.revision != before;
            if self.vim.mode == Mode::Insert {
                self.vim_start_insertion(command, changed);
            } else if changed {
                self.vim.last_change = Some(Change {
                    command,
                    insertion: None,
                });
            }
        }
        result
    }

    fn vim_count_digit(&self, key: KeyEvent) -> Option<usize> {
        let digit = printable(key)?.to_digit(10)? as usize;
        ((digit != 0 || self.vim.count != 0)
            && matches!(self.vim.pending, Pending::None | Pending::Operator { .. }))
        .then_some(digit)
    }

    pub(super) fn vim_dispatch(
        &mut self,
        key: KeyEvent,
        layout: &DraftLayout,
        now: Instant,
    ) -> VimKey {
        let mode = self.vim.mode;
        if mode == Mode::Disabled || key.kind == KeyEventKind::Release {
            return VimKey::Pass(key);
        }
        if matches!(
            (key.code, key.modifiers),
            (KeyCode::Esc, KeyModifiers::NONE) | (KeyCode::Char('['), KeyModifiers::CONTROL)
        ) {
            let was_pending = !matches!(self.vim.pending, Pending::None) || self.vim.count != 0;
            self.vim.clear_keys();
            match mode {
                Mode::Insert => {
                    self.vim_leave_insert();
                    return VimKey::Handled;
                }
                Mode::Visual { .. } => return VimKey::Handled,
                Mode::Normal if was_pending || key.code != KeyCode::Esc => return VimKey::Handled,
                _ => return VimKey::Pass(key),
            }
        }
        if mode == Mode::Insert {
            return self.vim_insert_key(key, now);
        }
        self.vim_clamp_cursor();
        let value = match (key.code, key.modifiers) {
            (KeyCode::Left, KeyModifiers::NONE) if self.text.is_empty() => {
                return VimKey::Pass(key);
            }
            (KeyCode::Left, KeyModifiers::NONE) => Some('h'),
            (KeyCode::Right, KeyModifiers::NONE) => Some('l'),
            (KeyCode::Up, KeyModifiers::NONE) => Some('k'),
            (KeyCode::Down, KeyModifiers::NONE) => Some('j'),
            (KeyCode::Home, KeyModifiers::NONE) => Some('0'),
            (KeyCode::End, KeyModifiers::NONE) => Some('$'),
            _ => printable(key),
        };
        let Some(ch) = value else {
            self.vim.pending = Pending::None;
            self.vim.count = 0;
            return VimKey::Pass(key);
        };
        if let Some(digit) = self.vim_count_digit(key) {
            self.vim.count = (self.vim.count * 10 + digit).min(999_999);
            return VimKey::Handled;
        }
        let count = std::mem::take(&mut self.vim.count).max(1);
        let pending = std::mem::take(&mut self.vim.pending);
        if let Some(result) = self.vim_pending_key(pending, key, ch, count) {
            return result;
        }
        if matches!(ch, 'j' | 'k') {
            let up = ch == 'k';
            let target = if up {
                layout.cursor_row.saturating_sub(count)
            } else {
                (layout.cursor_row + count).min(layout.rows.len() - 1)
            };
            if target != layout.cursor_row {
                self.place_cursor(layout, target, layout.cursor_column);
                self.vim_clamp_cursor();
            } else if mode == Mode::Normal {
                return VimKey::Pass(KeyEvent::new(
                    if up { KeyCode::Up } else { KeyCode::Down },
                    KeyModifiers::NONE,
                ));
            }
            return VimKey::Handled;
        }
        if let Some((destination, _)) = self.vim_motion(ch, count) {
            self.vim_move_to(destination);
            return VimKey::Handled;
        }
        self.vim_command(mode, ch, count)
    }

    fn vim_pending_key(
        &mut self,
        pending: Pending,
        key: KeyEvent,
        ch: char,
        count: usize,
    ) -> Option<VimKey> {
        match pending {
            Pending::None => None,
            Pending::G => {
                if ch == 'g' {
                    self.cursor = 0;
                }
                Some(VimKey::Handled)
            }
            Pending::Operator { key, count: before } => {
                Some(self.vim_operator_key(key, ch, before.saturating_mul(count)))
            }
            Pending::OperatorG(operator) => {
                if ch == 'g' {
                    return Some(self.vim_operate(operator, self.vim_line_range(0), true));
                }
                Some(VimKey::Handled)
            }
            Pending::Find {
                key: command,
                count,
                operator,
            } => {
                if let Some(target) = printable(key) {
                    self.vim.last_find = Some((command, target));
                    return Some(self.vim_find(command, target, count, operator));
                }
                Some(VimKey::Handled)
            }
            Pending::Replace(count) => {
                if printable(key).is_some() {
                    let range = self
                        .vim_visual_range()
                        .unwrap_or_else(|| self.vim_char_range(count));
                    let replacement = self.text[range.clone()]
                        .iter()
                        .map(|&old| if old == '\n' { old } else { ch })
                        .collect();
                    self.vim_replace(range, replacement);
                }
                Some(VimKey::Handled)
            }
            Pending::Indent { direction, count } => {
                if ch == direction {
                    let last = self.vim_following_line(count - 1);
                    self.vim_indent(self.vim_line_range(last), direction == '>');
                }
                Some(VimKey::Handled)
            }
            Pending::TextObject {
                around,
                operator,
                count,
            } => {
                if let Some(range) = self.vim_text_object(ch, around, count) {
                    if let Some(operator) = operator {
                        return Some(self.vim_operate(operator, range, false));
                    }
                    if !range.is_empty() {
                        self.vim.mode = Mode::Visual {
                            anchor: range.start,
                            lines: false,
                        };
                        self.cursor = range.end - 1;
                        self.snap_to_chip(false);
                    }
                }
                Some(VimKey::Handled)
            }
        }
    }

    fn vim_command(&mut self, mode: Mode, ch: char, count: usize) -> VimKey {
        match ch {
            'g' => self.vim.pending = Pending::G,
            'f' | 'F' | 't' | 'T' => {
                self.vim.pending = Pending::Find {
                    key: ch,
                    count,
                    operator: None,
                };
            }
            ';' | ',' => return self.vim_repeat_find(ch, count, None),
            '/' if mode == Mode::Normal => return VimKey::Search,
            'v' | 'V' => {
                let lines = ch == 'V';
                self.vim.mode = match mode {
                    Mode::Visual {
                        lines: selected, ..
                    } if selected == lines => Mode::Normal,
                    Mode::Visual { anchor, .. } => Mode::Visual { anchor, lines },
                    _ => Mode::Visual {
                        anchor: self.cursor,
                        lines,
                    },
                };
            }
            _ if matches!(mode, Mode::Visual { .. }) => return self.vim_visual_key(ch, count),
            'i' | 'I' | 'a' | 'A' | 'o' | 'O' => self.vim_enter_insert(ch),
            'd' | 'c' | 'y' => self.vim.pending = Pending::Operator { key: ch, count },
            '>' | '<' => {
                self.vim.pending = Pending::Indent {
                    direction: ch,
                    count,
                }
            }
            'x' | 's' => {
                return self.vim_operate(
                    if ch == 'x' { 'd' } else { 'c' },
                    self.vim_char_range(count),
                    false,
                );
            }
            'D' | 'C' => {
                return self.vim_operate(
                    ch.to_ascii_lowercase(),
                    self.cursor..self.line_end_at(self.vim_following_line(count - 1)),
                    false,
                );
            }
            'S' => return self.vim_operator_key('c', 'c', count),
            'Y' => return self.vim_operator_key('y', 'y', count),
            'r' => self.vim.pending = Pending::Replace(count),
            'p' | 'P' => return self.vim_paste(ch, None, count),
            'J' => {
                let last = self.vim_following_line(count.max(2) - 1);
                self.vim_join(self.vim_line_range(last));
            }
            'u' => {
                for _ in 0..count.min(self.edits.len()) {
                    self.undo();
                }
                self.vim_clamp_cursor();
            }
            _ => (),
        }
        VimKey::Handled
    }

    fn vim_insert_key(&mut self, key: KeyEvent, now: Instant) -> VimKey {
        let previous = self.vim.insert_prefix.take();
        let Some(ch) = printable(key) else {
            return VimKey::Pass(key);
        };
        if let Some((first, cursor, at)) = previous
            && now.saturating_duration_since(at) < Duration::from_secs(1)
            && self.cursor == cursor
            && self.text.get(cursor - 1) == Some(&first)
            && self.vim.remaps.contains(&[first, ch])
        {
            self.backspace();
            self.vim_leave_insert();
            return VimKey::Handled;
        }
        if self.vim.remaps.iter().any(|pair| pair[0] == ch) {
            self.insert_char(ch);
            self.vim.insert_prefix = Some((ch, self.cursor, now));
            VimKey::Handled
        } else {
            VimKey::Pass(key)
        }
    }

    pub(super) fn vim_leave_insert(&mut self) {
        self.vim_finish_insertion();
        self.vim.mode = Mode::Normal;
        if self.cursor > self.line_start() {
            self.left();
        }
        self.close_edit_group();
    }

    fn vim_enter_insert(&mut self, key: char) {
        self.close_edit_group();
        self.vim.mode = Mode::Insert;
        match key {
            'I' => self.cursor = self.vim_first_non_blank(self.line_start(), self.line_end()),
            'a' if self.cursor < self.line_end() => self.right(),
            'A' => self.end(),
            'o' => {
                self.end();
                self.insert("\n");
            }
            'O' => {
                self.home();
                self.insert("\n");
                self.left();
            }
            _ => (),
        }
    }
}
