use super::Prompt;
use crate::tui::completion;
use crate::tui::editor::{DraftLayout, Editor};
use crossterm::event::{Event, MouseEvent};

impl Prompt {
    pub(in crate::tui) fn click_draft(
        &self,
        event: MouseEvent,
        editor: &mut Editor,
        layout: &DraftLayout,
    ) -> bool {
        let Some((column, row)) = self.mouse.as_ref().and_then(|mouse| mouse.click(event)) else {
            return false;
        };
        let region = &self.draft_region;
        let Some(visible_row) = row.checked_sub(region.top).map(usize::from) else {
            return false;
        };
        if visible_row >= region.len {
            return false;
        }
        let column = usize::from(column.saturating_sub(region.prefix));
        editor.place_cursor(layout, region.first + visible_row, column);
        true
    }

    fn completion_at(&self, (column, row): (u16, u16)) -> Option<usize> {
        if let Some((top, menu)) = &self.completion_menu {
            return row
                .checked_sub(*top)
                .and_then(|row| menu.entry_at(usize::from(row)));
        }
        let completion = self.completion.as_ref()?;
        (row == self.size.1 - 1)
            .then(|| completion.choice_at(column))
            .flatten()
    }

    pub(in crate::tui) fn hover(&mut self, event: &Event) -> bool {
        let message = self.message_hover.event(self.mouse.as_ref(), event);
        let pointer = match event {
            Event::Mouse(event) => {
                let Some(point) = self.mouse.as_ref().and_then(|mouse| mouse.hover(*event)) else {
                    return message;
                };
                Some(point)
            }
            Event::FocusLost => {
                self.links.cancel();
                None
            }
            _ => return message,
        };
        let previous = std::mem::replace(&mut self.completion_pointer, pointer);
        message
            || previous.and_then(|point| self.completion_at(point))
                != pointer.and_then(|point| self.completion_at(point))
    }

    pub(in crate::tui) fn click_completion(
        &mut self,
        event: MouseEvent,
        editor: &mut Editor,
        suggestions: completion::Suggestions<'_>,
    ) -> bool {
        let Some(choice) = self
            .mouse
            .as_ref()
            .and_then(|mouse| mouse.click(event))
            .and_then(|point| self.completion_at(point))
        else {
            return false;
        };
        if let Some(command) = self
            .completion
            .as_ref()
            .and_then(|line| line.shortcut(choice))
        {
            if editor.text().is_empty() {
                editor.replace_text(command);
            }
        } else {
            suggestions.insert(editor, choice);
        }
        self.completion_pointer = None;
        true
    }
}
