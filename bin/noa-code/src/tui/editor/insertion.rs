use std::collections::HashSet;
use std::ops::Range;
use std::path::Path;
use std::time::Instant;

use noa_code_core::Image;

use super::queued_draft::{image_number, next_unused_number};
use super::{CollapsedPaste, Editor, ImageChip, MAX_DRAFT_IMAGE_BYTES};

impl Editor {
    pub(in crate::tui) fn paste_image(&mut self) -> Option<String> {
        if self.text.first().is_some_and(|ch| matches!(ch, '/' | '!')) {
            return Some("Paste images into a chat prompt.".to_owned());
        }
        let Some(image) = crate::tui::copy::read_image() else {
            return Some("No supported image in the clipboard.".to_owned());
        };
        self.insert_image(image).err().map(str::to_owned)
    }

    pub(super) fn insert_image(&mut self, image: Image) -> Result<(), &'static str> {
        self.check_image_size(image.base64().len())?;
        let used = self.image_numbers();
        let number = next_unused_number(&mut self.next_image, &used);
        let label = format!("[Image #{number}]");
        let start = self.cursor;
        self.replace(start..start, label.chars().collect(), true, None);
        let index = self.images.partition_point(|chip| chip.range.start < start);
        self.images.insert(
            index,
            ImageChip {
                range: start..self.cursor,
                image,
            },
        );
        Ok(())
    }

    fn check_image_size(&self, added: usize) -> Result<(), &'static str> {
        Self::check_image_total(self.images.iter(), added)
    }

    pub(super) fn check_image_total<'a>(
        images: impl Iterator<Item = &'a ImageChip>,
        added: usize,
    ) -> Result<(), &'static str> {
        let current: usize = images.map(|chip| chip.image.base64().len()).sum();
        if added != 0 && current + added > MAX_DRAFT_IMAGE_BYTES {
            return Err("Clipboard images are too large for one prompt.");
        }
        Ok(())
    }

    pub(super) fn image_numbers(&self) -> HashSet<usize> {
        self.images
            .iter()
            .filter_map(|chip| image_number(&self.text[chip.range.clone()]))
            .collect()
    }

    pub(in crate::tui) fn replace_emoji_shortcode(&mut self) -> bool {
        let before: String = self.text[..self.cursor].iter().collect();
        let Some((start, emoji)) = crate::tui::emoji::completed(&before) else {
            return false;
        };
        self.replace_range(start..self.cursor, emoji);
        true
    }

    pub(in crate::tui) fn replace_range(&mut self, range: Range<usize>, value: &str) {
        self.replace(range, Self::input(value), false, None);
    }

    pub(in crate::tui) fn replace_plain(
        &mut self,
        range: Range<usize>,
        text: Vec<char>,
        pasted: bool,
    ) -> &[char] {
        self.replace(range, text, pasted, None)
    }

    pub fn replace_text(&mut self, value: &str) {
        self.replace_range(0..self.text.len(), value);
    }

    pub fn insert(&mut self, value: &str) {
        self.replace_range(self.cursor..self.cursor, value);
    }

    pub(in crate::tui) fn insert_ide_mentions(
        &mut self,
        ide: &crate::ide::Session,
        cwd: &Path,
    ) -> bool {
        if self.history_search.is_some()
            || self.text.iter().find(|ch| !ch.is_whitespace()) == Some(&'!')
        {
            return false;
        }
        let mut text = ide.take_mentions(cwd).collect::<String>();
        if text.is_empty() {
            return false;
        }
        if self.cursor > 0 && !self.text[self.cursor - 1].is_whitespace() {
            text.insert(0, ' ');
        }
        self.insert(&text);
        true
    }

    pub(in crate::tui) fn insert_char(&mut self, ch: char) {
        if !ch.is_control() {
            self.replace(
                self.cursor..self.cursor,
                vec![ch],
                false,
                Some(Instant::now()),
            );
        }
    }

    pub(in crate::tui) fn newline_on_enter(&mut self, modified: bool) -> bool {
        let start = if self.text[..self.cursor].ends_with(&['\\'])
            && self.collapsed_at(self.cursor - 1).is_none()
        {
            self.cursor - 1
        } else if !modified {
            return false;
        } else {
            self.cursor
        };
        self.replace(start..self.cursor, vec!['\n'], false, Some(Instant::now()));
        true
    }

    pub(in crate::tui) fn insert_paste(&mut self, value: &str) {
        self.replace(
            self.cursor..self.cursor,
            Self::input(value),
            true,
            Some(Instant::now()),
        );
    }

    pub(in crate::tui) fn insert_agent_paste(&mut self, value: &str) {
        let text = Self::normalized_input(value, true);
        if let Some(paste) = self
            .collapsed
            .iter()
            .rev()
            .find(|paste| self.text[paste.range.clone()] == text)
        {
            let cursor = self.cursor;
            self.replace(paste.range.clone(), text, true, None);
            self.cursor = cursor;
        } else if text.iter().copied().map(char::len_utf16).sum::<usize>() > 800
            || text.iter().filter(|&&ch| ch == '\n').take(3).count() == 3
        {
            let start = self.cursor;
            self.replace(start..start, text, true, None);
            let number = next_unused_number(
                &mut self.next_paste,
                &self.collapsed.iter().map(|paste| paste.number).collect(),
            );
            let index = self
                .collapsed
                .partition_point(|paste| paste.range.start < start);
            self.collapsed.insert(
                index,
                CollapsedPaste {
                    range: start..self.cursor,
                    number,
                },
            );
        } else {
            self.replace(self.cursor..self.cursor, text, true, Some(Instant::now()));
        }
    }

    pub(in crate::tui) fn has_collapsed_pastes(&self) -> bool {
        !self.collapsed.is_empty()
    }

    pub(in crate::tui) fn has_pasted_input(&self) -> bool {
        self.pasted.contains(&true)
    }

    pub(in crate::tui) fn completion_at_cursor(&self) -> bool {
        self.cursor
            .checked_sub(1)
            .is_none_or(|index| self.collapsed_at(index).is_none())
    }

    pub(super) fn collapsed_at(&self, index: usize) -> Option<&CollapsedPaste> {
        let next = self
            .collapsed
            .partition_point(|paste| paste.range.end <= index);
        self.collapsed
            .get(next)
            .filter(|paste| paste.range.contains(&index))
    }
}
