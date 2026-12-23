use std::time::Instant;

use super::{Change, ChangeCommand, InsertedText, Insertion, Mode, Selection, VimKey, printable};
use crate::tui::editor::Editor;

impl Editor {
    pub(super) fn vim_start_insertion(&mut self, command: ChangeCommand, command_changed: bool) {
        self.vim.insertion = Some(Insertion {
            length: self.text.len(),
            cursor: self.cursor,
            prefix: self.text.len(),
            suffix: self.text.len(),
            command,
            command_changed,
        });
    }

    pub(super) fn vim_finish_insertion(&mut self) {
        let Some(insert) = self.vim.insertion.take() else {
            return;
        };
        let old_end = insert.length - insert.suffix;
        let new_end = self.text.len() - insert.suffix;
        let insertion =
            (insert.prefix < old_end || insert.prefix < new_end).then(|| InsertedText {
                offset: insert.prefix as isize - insert.cursor as isize,
                removed: old_end - insert.prefix,
                text: self.copy_draft(insert.prefix..new_end),
                cursor_from_end: self.cursor as isize - new_end as isize,
            });
        if insertion.is_some() || insert.command_changed {
            self.vim.last_change = Some(Change {
                command: insert.command,
                insertion,
            });
        }
    }

    pub(super) fn vim_selection_shape(&self) -> Option<Selection> {
        let range = self.vim_visual_range()?;
        if matches!(self.vim.mode, Mode::Visual { lines: true, .. }) {
            let separators = range
                .filter(|&i| self.text[i] == '\n' && !self.vim_is_chip(i))
                .count();
            Some(Selection::Lines(separators + 1))
        } else {
            Some(Selection::Characters(range.len()))
        }
    }

    fn vim_restore_selection(&mut self, selection: Selection) {
        let anchor = self.cursor;
        let (lines, end) = match selection {
            Selection::Characters(length) => (
                false,
                anchor
                    .saturating_add(length.saturating_sub(1))
                    .min(self.text.len()),
            ),
            Selection::Lines(length) => (true, self.vim_following_line(length - 1)),
        };
        self.vim.mode = Mode::Visual { anchor, lines };
        self.cursor = end;
        self.snap_to_chip(false);
    }

    pub(super) fn vim_repeat_change(&mut self, count: usize, width: usize, now: Instant) -> VimKey {
        let Some(change) = self.vim.last_change.take() else {
            return VimKey::Handled;
        };
        self.close_edit_group();
        let before = self.vim.revision;
        let register = self.vim.register.clone();
        self.vim.replay_time = Some(now);
        self.vim_clamp_cursor();
        if let Some(selection) = change.command.selection {
            self.vim_restore_selection(selection);
        } else {
            let replace = change.command.keys.first().and_then(|&key| printable(key)) == Some('r');
            self.vim.count = if count == 0 || replace {
                change.command.count
            } else {
                count
            };
        }
        let mut result = VimKey::Handled;
        for &key in &change.command.keys {
            let layout = self.layout(width);
            result = self.vim_dispatch(key, &layout, now);
        }
        if let Some(insert) = &change.insertion
            && (self.vim.mode == Mode::Insert || change.command.keys.is_empty())
        {
            self.vim.mode = Mode::Insert;
            let start = self
                .cursor
                .saturating_add_signed(insert.offset)
                .min(self.text.len());
            let end = start.saturating_add(insert.removed).min(self.text.len());
            let range = self.with_chip_boundaries(start..end);
            match self.yank(insert.text.clone(), range) {
                Ok(()) => {
                    self.cursor = self
                        .cursor
                        .saturating_add_signed(insert.cursor_from_end)
                        .min(self.text.len());
                    self.snap_to_chip(false);
                }
                Err(error) => result = VimKey::Error(error),
            }
        }
        if self.vim.mode == Mode::Insert {
            self.vim_leave_insert();
        } else {
            self.vim.mode = Mode::Normal;
        }
        self.vim.clear_keys();
        self.vim.replay_time = None;
        self.close_edit_group();
        if matches!(result, VimKey::Error(_)) && self.vim.revision != before {
            self.undo();
            self.vim.register = register;
        }
        self.vim.last_change = Some(change);
        result
    }
}
