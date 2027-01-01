use std::borrow::Cow;
use std::ops::Range;

use unicode_width::UnicodeWidthChar;

use super::Editor;

pub(in crate::tui) struct DraftLayout {
    pub rows: Vec<Range<usize>>,
    pub cursor_row: usize,
    pub cursor_column: usize,
    pub width: usize,
}

impl Editor {
    pub(in crate::tui) fn layout(&self, width: usize) -> DraftLayout {
        Self::layout_text(&self.text, self.cursor, width)
    }

    fn displayed(&self) -> (Cow<'_, [char]>, usize) {
        if self.collapsed.is_empty() && !self.text.contains(&'\t') {
            return (Cow::Borrowed(&self.text), self.cursor);
        }
        let mut text = Vec::new();
        let mut index = 0;
        let mut cursor = 0;
        let mut collapsed = self.collapsed.iter().peekable();
        while index < self.text.len() {
            if index == self.cursor {
                cursor = text.len();
            }
            if let Some(paste) = collapsed.next_if(|paste| paste.range.start == index) {
                text.extend(format!("[Pasted text #{}]", paste.number).chars());
                index = paste.range.end;
            } else {
                match self.text[index] {
                    '\t' => text.extend([' '; 4]),
                    ch => text.push(ch),
                }
                index += 1;
            }
        }
        if self.cursor == self.text.len() {
            cursor = text.len();
        }
        (Cow::Owned(text), cursor)
    }

    pub(in crate::tui) fn displayed_text(&self) -> String {
        self.displayed().0.iter().collect()
    }

    pub(in crate::tui) fn displayed_line(&self, width: usize) -> (String, usize) {
        let (text, cursor) = self.displayed();
        Self::line_at(&text, cursor, width)
    }

    pub(in crate::tui) fn displayed_as_one_line(&self, width: usize) -> (String, usize) {
        let (text, cursor) = self.displayed();
        let text: Vec<char> = text
            .iter()
            .map(|&ch| if ch == '\n' { ' ' } else { ch })
            .collect();
        Self::line_at(&text, cursor, width)
    }

    fn line_at(text: &[char], cursor: usize, width: usize) -> (String, usize) {
        let layout = Self::layout_text(text, cursor, width);
        (
            text[layout.rows[layout.cursor_row].clone()]
                .iter()
                .collect(),
            layout.cursor_column,
        )
    }

    pub(in crate::tui) fn layout_text(
        text: &[char],
        text_cursor: usize,
        width: usize,
    ) -> DraftLayout {
        let mut rows = Vec::new();
        let mut start = 0;
        let mut column = 0;
        let mut cursor = (0, 0);
        for (index, &ch) in text.iter().enumerate() {
            let cells = ch.width().unwrap_or(0).min(width);
            if column > 0 && column + cells > width {
                rows.push(start..index);
                start = index;
                column = 0;
            }
            if index == text_cursor {
                cursor = (rows.len(), column);
            }
            if ch == '\n' {
                rows.push(start..index);
                start = index + 1;
                column = 0;
            } else {
                column += cells;
            }
        }
        if text_cursor == text.len() {
            cursor = (rows.len(), column);
        }
        rows.push(start..text.len());
        DraftLayout {
            rows,
            cursor_row: cursor.0,
            cursor_column: cursor.1,
            width,
        }
    }

    pub(in crate::tui) fn vertical(&mut self, up: bool, layout: &DraftLayout) -> bool {
        let target = if up {
            layout.cursor_row.checked_sub(1)
        } else {
            Some(layout.cursor_row + 1)
        };
        let Some(target) = target.filter(|&row| row < layout.rows.len()) else {
            return false;
        };
        self.place_cursor(layout, target, layout.cursor_column);
        true
    }

    pub(in crate::tui) fn place_cursor(&mut self, layout: &DraftLayout, row: usize, cell: usize) {
        let row = &layout.rows[row];
        let mut column = 0;
        self.cursor = row.start;
        for index in row.clone() {
            column += self.text[index].width().unwrap_or(0).min(layout.width);
            if column > cell {
                break;
            }
            self.cursor = index + 1;
        }
        if self.cursor == row.end && self.text.get(row.end).is_some_and(|&ch| ch != '\n') {
            self.cursor = row.end - 1;
        }
        self.snap_to_chip(false);
    }
}
