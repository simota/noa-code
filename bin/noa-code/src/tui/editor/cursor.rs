use super::Editor;

impl Editor {
    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
        self.snap_to_chip(false);
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.text.len());
        self.snap_to_chip(true);
    }

    pub(super) fn snap_to_chip(&mut self, forward: bool) {
        let cursor = self
            .chip_ranges()
            .find(|chip| chip.start < self.cursor && self.cursor < chip.end)
            .map(|chip| if forward { chip.end } else { chip.start });
        if let Some(cursor) = cursor {
            self.cursor = cursor;
        }
    }

    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }

    pub(super) fn line_start(&self) -> usize {
        self.line_start_at(self.cursor)
    }

    pub(super) fn line_start_at(&self, mut end: usize) -> usize {
        while let Some(index) = self.text[..end].iter().rposition(|&ch| ch == '\n') {
            let Some(paste) = self.collapsed_at(index) else {
                return index + 1;
            };
            end = paste.range.start;
        }
        0
    }

    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }

    pub(super) fn line_end(&self) -> usize {
        self.line_end_at(self.cursor)
    }

    pub(super) fn line_end_at(&self, mut start: usize) -> usize {
        while let Some(offset) = self.text[start..].iter().position(|&ch| ch == '\n') {
            let index = start + offset;
            let Some(paste) = self.collapsed_at(index) else {
                return index;
            };
            start = paste.range.end;
        }
        self.text.len()
    }
}
