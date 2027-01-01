use super::{Prompt, PromptDisplay};
use crate::tui::keybindings::ScrollKey;
use crate::tui::mentions::EditorWorkspace;
use crate::tui::{diff_panel, file_preview, keybindings, mouse, transcript};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use std::io;

impl Prompt {
    pub(in crate::tui) fn diff_panel(&self) -> Option<&diff_panel::Shared> {
        match &self.display {
            Some(PromptDisplay::Fullscreen { diff_panel, .. }) => Some(diff_panel),
            _ => None,
        }
    }

    pub(in crate::tui) fn poll_diff(&self) -> (bool, bool) {
        self.diff_panel().map_or((false, false), |panel| {
            let mut panel = panel.lock().expect("diff panel");
            let changed = panel.poll();
            (panel.visible(), changed)
        })
    }

    pub(in crate::tui) fn diff_key(&self, key: KeyEvent, binding: &keybindings::ChatKey) -> bool {
        self.diff_region.is_some_and(|(_, _, height)| {
            let mut panel = self
                .diff_panel()
                .expect("visible diff panel")
                .lock()
                .expect("diff panel");
            if panel.picking() {
                return panel.key(key, height);
            }
            match binding {
                keybindings::ChatKey::CycleDiffBase => {
                    panel.cycle();
                    true
                }
                keybindings::ChatKey::Pass => panel.key(key, height),
                _ => false,
            }
        })
    }

    pub(in crate::tui) fn key_context(&self) -> keybindings::KeyContext {
        if self.diff_region.is_some() {
            keybindings::KeyContext::ChatAndDiff
        } else if self.display.is_some() {
            keybindings::KeyContext::ChatAndScroll
        } else {
            keybindings::KeyContext::Chat
        }
    }

    pub(in crate::tui) fn scroll_binding(
        &mut self,
        binding: keybindings::ScrollKey,
    ) -> io::Result<bool> {
        if let Some(action) = binding.movement(self.output_height) {
            return Ok(self.move_output(action));
        }
        if binding == keybindings::ScrollKey::Unbound {
            return Ok(true);
        }
        let action = self
            .selection
            .lock()
            .expect("mouse selection")
            .binding(binding, &mut self.out)?;
        if let mouse::SelectionKey::Scroll(delta) = action {
            self.move_output(transcript::ScrollAction::Move(delta));
        }
        Ok(action != mouse::SelectionKey::Ignored)
    }

    pub(in crate::tui) fn scroll_output(&mut self, key: KeyEvent) -> bool {
        use transcript::ScrollAction;

        if (key.code, key.modifiers) == (KeyCode::Char('o'), KeyModifiers::ALT)
            && let Some(PromptDisplay::Fullscreen { scroll, .. }) = &self.display
        {
            scroll
                .lock()
                .expect("fullscreen scroll")
                .toggle_all_disclosures();
            return true;
        }
        let action = match (key.code, key.modifiers) {
            (KeyCode::PageUp, KeyModifiers::NONE) => return self.move_half_page(-1),
            (KeyCode::PageDown, KeyModifiers::NONE) => return self.move_half_page(1),
            (KeyCode::Home, KeyModifiers::CONTROL) => ScrollAction::Start,
            (KeyCode::End, KeyModifiers::CONTROL) => ScrollAction::End,
            _ => return false,
        };
        self.move_output(action)
    }

    fn move_half_page(&mut self, delta: isize) -> bool {
        ScrollKey::HalfPage(delta)
            .movement(self.output_height)
            .is_some_and(|action| self.move_output(action))
    }

    pub(in crate::tui) fn selection_key(&mut self, key: KeyEvent) -> io::Result<bool> {
        let action =
            self.selection
                .lock()
                .expect("mouse selection")
                .key(key, &mut self.out, false)?;
        if let mouse::SelectionKey::Scroll(delta) = action {
            self.move_output(transcript::ScrollAction::Move(delta));
        }
        Ok(action != mouse::SelectionKey::Ignored)
    }

    pub(in crate::tui) fn scroll_mouse(
        &mut self,
        event: MouseEvent,
        bindings: &mut keybindings::ChatInput,
        workspace: Option<EditorWorkspace<'_>>,
    ) -> io::Result<bool> {
        if self.mouse.is_some()
            && let Some(binding) = bindings.scroll_wheel(event)
            && self.scroll_binding(binding)?
        {
            self.links.cancel();
            return Ok(true);
        }
        let Some(mouse) = &self.mouse else {
            return Ok(false);
        };
        if let Some(target) = self.links.pointer(event, mouse.clicks_enabled())
            && let Some(PromptDisplay::Fullscreen {
                diff_panel, notice, ..
            }) = &mut self.display
        {
            if !event.modifiers.is_empty() {
                if let Err(error) = target.open(|path| {
                    let workspace = workspace.ok_or(io::ErrorKind::PermissionDenied)?;
                    let rules = workspace
                        .permissions
                        .ok_or(io::ErrorKind::PermissionDenied)?;
                    rules.resolve_workspace_path(workspace.cwd, path, workspace.launch_roots)
                }) {
                    *notice = Some(format!("Cannot open link: {error}"));
                }
            } else if let Some(location) = target.preview()
                && let Some(workspace) = workspace
                && let Some(rules) = workspace.permissions
            {
                match file_preview::Preview::open(workspace.cwd, rules, location) {
                    Ok(preview) => {
                        diff_panel.lock().expect("diff panel").show_file(preview);
                        *notice = None;
                    }
                    Err(error) => *notice = Some(format!("Cannot preview file: {error}")),
                }
            } else {
                return Ok(false);
            }
            *self.selection.lock().expect("mouse selection") = Default::default();
            return Ok(true);
        }
        if let Some((x, width, height)) = self.diff_region
            && event.column >= x
            && event.column < x + width
            && event.row < height
        {
            let mut panel = self
                .diff_panel()
                .expect("visible diff panel")
                .lock()
                .expect("diff panel");
            if let Some(delta) = mouse.scroll(event) {
                panel.scroll(delta);
                return Ok(true);
            }
            if let Some((column, row)) = mouse.click(event) {
                let error = panel.click(row, column - x, width, height);
                drop(panel);
                if let Some(error) = error
                    && let Some(PromptDisplay::Fullscreen { notice, .. }) = &mut self.display
                {
                    *notice = Some(error);
                }
                return Ok(true);
            }
        }
        if let Some(delta) = mouse.scroll(event) {
            if delta != 0 {
                self.move_output(transcript::ScrollAction::Move(delta));
            }
            return Ok(true);
        }
        if let Some((column, row)) = mouse.click(event)
            && self
                .jump_to_bottom
                .is_some_and(|(y, width)| row == y && usize::from(column) < width)
        {
            return Ok(self.move_output(transcript::ScrollAction::End));
        }
        if let Some((column, 0)) = mouse.click(event)
            && let Some((width, position)) = self.previous_prompt
            && usize::from(column) < width
            && let Some(PromptDisplay::Fullscreen { scroll, .. }) = &self.display
        {
            scroll.lock().expect("fullscreen scroll").reveal(position);
            return Ok(true);
        }
        if let Some((column, row)) = mouse.click(event)
            && let Some(&(_, disclosure, heading)) = self
                .disclosures
                .iter()
                .find(|(y, disclosure, _)| *y == row && usize::from(column) < disclosure.columns)
            && let Some(PromptDisplay::Fullscreen { scroll, .. }) = &self.display
        {
            scroll
                .lock()
                .expect("fullscreen scroll")
                .toggle_disclosure(disclosure.group, heading);
            *self.selection.lock().expect("mouse selection") = Default::default();
            return Ok(true);
        }
        let copy_on_select = match &self.display {
            Some(
                PromptDisplay::Focus(_, _, enabled)
                | PromptDisplay::Fullscreen {
                    copy_on_select: enabled,
                    ..
                },
            ) => *enabled,
            None => return Ok(false),
        };
        let update = self.selection.lock().expect("mouse selection").mouse(
            mouse,
            event,
            &mut self.out,
            copy_on_select,
        )?;
        Ok(update.handled)
    }

    fn move_output(&mut self, action: transcript::ScrollAction) -> bool {
        use transcript::ScrollAction;

        match &self.display {
            Some(PromptDisplay::Focus(..)) => {
                self.focus_offset = match action {
                    ScrollAction::Move(delta) => self.focus_offset.saturating_add_signed(-delta),
                    ScrollAction::Start => usize::MAX,
                    ScrollAction::End => 0,
                    ScrollAction::Stay => self.focus_offset,
                };
            }
            Some(PromptDisplay::Fullscreen { scroll, .. }) => {
                scroll.lock().expect("fullscreen scroll").action = action;
            }
            None => return false,
        }
        true
    }
}
