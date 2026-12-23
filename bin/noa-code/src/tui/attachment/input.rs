use super::*;

impl View {
    pub(super) fn toggle_diff(
        &mut self,
        attached: &Attachment,
        state: AttachmentState,
        size: (u16, u16),
    ) {
        if self.diff_panel.is_open() {
            self.diff_panel.close();
            self.notice = self.diff_panel.remember(false).err().unwrap_or_default();
        } else if state.label() == "Stopped" {
            self.notice = "This session has stopped.".to_owned();
        } else if diff_panel::region(size.0, size.1.saturating_sub(4)).is_none() {
            self.notice = "Enlarge the terminal to open the diff panel (110 columns).".to_owned();
        } else {
            self.diff_panel.open_attached(attached.diff_request_pipe());
            self.notice = self.diff_panel.remember(true).err().unwrap_or_default();
        }
    }

    pub(super) fn maybe_open_diff(
        &mut self,
        attached: &Attachment,
        state: AttachmentState,
        size: (u16, u16),
    ) -> bool {
        if matches!(state, AttachmentState::Running | AttachmentState::Idle)
            && diff_panel::region(size.0, size.1.saturating_sub(4)).is_some()
            && self.diff_panel.should_auto_open(size.0)
        {
            let requests = attached.diff_request_pipe();
            if crate::review::attached::workspace_edited(&requests) {
                self.diff_panel.open_attached(requests);
                return true;
            }
        }
        false
    }

    pub(super) fn diff_mouse(
        &mut self,
        capture: &crate::tui::mouse::Capture,
        event: MouseEvent,
    ) -> Option<bool> {
        let (x, width, height) = self.diff_region?;
        if event.column < x || event.column >= x + width || event.row >= height {
            return None;
        }
        if let Some(delta) = capture.scroll(event) {
            self.diff_panel.scroll(delta);
        } else if let Some((column, row)) = capture.click(event) {
            if row == 0 && column == x + width - 1 {
                self.preview_request = None;
            }
            if let Some(error) = self.diff_panel.click(row, column - x, width, height) {
                self.notice = error;
            }
        } else {
            return Some(false);
        }
        Some(true)
    }

    pub(super) fn scroll_binding(&mut self, binding: ScrollKey) -> io::Result<bool> {
        if let Some(action) = binding.movement(self.output_height) {
            self.scroll.action = action;
            return Ok(true);
        }
        if binding == ScrollKey::Unbound {
            return Ok(true);
        }
        let action = self.selection.binding(binding, &mut io::stderr().lock())?;
        if let crate::tui::mouse::SelectionKey::Scroll(delta) = action {
            self.scroll.action = ScrollAction::Move(delta);
        }
        Ok(action != crate::tui::mouse::SelectionKey::Ignored)
    }

    pub(super) fn link_input(
        &mut self,
        attached: &Attachment,
        capture: &crate::tui::mouse::Capture,
        event: MouseEvent,
    ) -> bool {
        let Some(target) = self.link_mouse.pointer(event, capture.clicks_enabled()) else {
            return false;
        };
        if event.modifiers.is_empty()
            && let Some(location) = target.preview()
        {
            self.preview_request = Some(file_preview::attached::request(
                attached.file_preview_request_pipe(),
                location,
            ));
            self.notice.clear();
            self.selection = Default::default();
            return true;
        }
        let result = match target.as_ref() {
            file_preview::Target::Web(url) => file_preview::open_browser(url),
            file_preview::Target::File { location, .. } => {
                attached.resolve_file_link(&location.path).map(|id| {
                    self.file_link_requests.insert(id);
                })
            }
        };
        self.selection = Default::default();
        self.link_notice(result);
        true
    }

    pub(super) fn poll_file_preview(&mut self) -> bool {
        let Some(request) = &mut self.preview_request else {
            return false;
        };
        let outcome = match request.try_recv() {
            Ok(outcome) => outcome,
            Err(oneshot::error::TryRecvError::Empty) => return false,
            Err(oneshot::error::TryRecvError::Closed) => Err(io::Error::other(
                "The background worker did not return a preview.",
            )),
        };
        self.preview_request = None;
        match outcome {
            Ok(preview) => {
                self.diff_panel.show_file(preview);
                self.notice.clear();
            }
            Err(error) => self.notice = format!("Cannot preview file: {error}"),
        }
        true
    }

    pub(super) fn link_notice(&mut self, result: io::Result<()>) {
        self.notice = result
            .err()
            .map_or_else(String::new, |error| format!("Cannot open link: {error}"));
    }

    pub(super) fn mouse_input(
        &mut self,
        capture: &crate::tui::mouse::Capture,
        event: MouseEvent,
        layout: &mut crate::tui::DraftLayout,
        height: u16,
    ) -> io::Result<bool> {
        if let Some(delta) = capture.scroll(event) {
            if self.approval.is_some() {
                self.approval_scroll = self.approval_scroll.saturating_add_signed(delta);
            } else if delta != 0 {
                self.scroll.action = ScrollAction::Move(delta);
            }
            return Ok(true);
        }
        if let Some((column, row)) = capture.click(event)
            && self
                .jump_to_bottom
                .is_some_and(|(y, width)| row == y && usize::from(column) < width)
        {
            self.scroll.action = ScrollAction::End;
            return Ok(true);
        }
        if let Some((column, 1)) = capture.click(event)
            && let Some((width, position)) = self.previous_prompt
            && usize::from(column) < width
        {
            self.scroll.reveal(position);
            return Ok(true);
        }
        if let Some((column, row)) = capture.click(event)
            && let Some((_, disclosure, position)) = self
                .peer_disclosures
                .iter()
                .find(|(y, disclosure, _)| *y == row && usize::from(column) < disclosure.columns)
        {
            self.scroll.toggle_disclosure(disclosure.group, *position);
            self.selection = Default::default();
            return Ok(true);
        }
        let selection = self.selection.mouse(
            capture,
            event,
            &mut io::stderr().lock(),
            self.copy_on_select,
        )?;
        if selection.handled {
            return Ok(selection.changed);
        }
        if let Some((column, row)) = capture.click(event)
            && height >= 5
            && row == height - 3
        {
            let column = usize::from(column).saturating_sub(self.input_prefix().width());
            self.draft.place_cursor(layout, layout.cursor_row, column);
            let pending = self.chat.chord.deadline.is_some();
            self.chat.chord.cancel();
            let next = self.draft.layout(layout.width);
            if selection.changed || pending || next.cursor_row != layout.cursor_row {
                return Ok(true);
            }
            if next.cursor_column != layout.cursor_column {
                let x = self.input_prefix().width() + next.cursor_column;
                crossterm::execute!(io::stderr(), MoveTo(x as u16, row))?;
                *layout = next;
            }
        }
        Ok(selection.changed)
    }

    pub(super) fn approval_event(
        &mut self,
        attached: &mut Attachment,
        event: &Event,
        approval_comments: bool,
        mouse: Option<&crate::tui::mouse::Capture>,
    ) -> Step {
        if let Some(id) = self.approval.as_deref() {
            if attached.pending_peer_review()
                && matches!(event, Event::Key(key) if key.code == KeyCode::Esc
                    && key.modifiers.is_empty() && key.kind != KeyEventKind::Release)
            {
                match attached.submit_content("n", Some(id), false, false, None, None) {
                    Ok(()) => {
                        self.draft.clear();
                        self.notice.clear();
                    }
                    Err(error) => self.notice = error.to_string(),
                }
                return Step::Redraw;
            }
            if approval_comments
                && self.draft.text().is_empty()
                && self.approval_buttons.comment_caption().is_none()
                && matches!(event, Event::Key(key) if key.code == KeyCode::Left
                    && key.modifiers.is_empty() && key.kind != KeyEventKind::Release)
            {
                return Step::Exit;
            }
            match self.approval_buttons.input(event, &mut self.draft, mouse) {
                approval_choices::Input::Pass => {}
                approval_choices::Input::Redraw => {
                    return Step::Redraw;
                }
                approval_choices::Input::Answer(answer) => {
                    let (allowed, comment) = answer.into_attached();
                    let result = if approval_comments {
                        attached.submit_permission(id, allowed, comment.as_deref())
                    } else {
                        let response = if allowed { "y" } else { "n" };
                        attached.submit_content(response, Some(id), false, false, None, None)
                    };
                    match result {
                        Ok(()) => {
                            self.draft.clear();
                            self.notice.clear();
                        }
                        Err(error) => {
                            if let Some(comment) = comment {
                                self.draft.replace_text(&comment);
                            }
                            self.notice = error.to_string();
                        }
                    }
                    return Step::Redraw;
                }
            }
        }
        Step::Pass
    }

    pub(super) fn mouse_event(
        &mut self,
        attached: &Attachment,
        mouse: Option<&crate::tui::mouse::Capture>,
        event: MouseEvent,
        layout: &mut crate::tui::DraftLayout,
        height: u16,
    ) -> io::Result<bool> {
        if let Some(capture) = mouse
            && let Some(changed) = self.diff_mouse(capture, event)
        {
            self.link_mouse.cancel();
            Ok(changed)
        } else if mouse.is_some()
            && self.approval.is_none()
            && let Some(action) = self.chat.scroll_wheel(event)
            && self.scroll_binding(action)?
        {
            self.link_mouse.cancel();
            Ok(true)
        } else if let Some(capture) = mouse {
            Ok(self.link_input(attached, capture, event)
                || self.mouse_input(capture, event, layout, height)?)
        } else {
            Ok(false)
        }
    }

    pub(super) fn cancel_stopped_requests(&mut self, state: AttachmentState) -> bool {
        let mut stopped = false;
        if state.label() == "Stopped" && self.model_picker_request.take().is_some() {
            self.notice = "This session has stopped.".to_owned();
            stopped = true;
        }
        if matches!(
            state,
            AttachmentState::Stopped | AttachmentState::Done | AttachmentState::Error
        ) {
            let status_pending = self.status_request.take().is_some();
            let context_pending = self.context_request.take().is_some();
            let stop_pending = self.kill_agents_request.take().is_some();
            let link_pending = !self.file_link_requests.is_empty();
            self.file_link_requests.clear();
            let preview_pending = self.preview_request.take().is_some();
            let diff_open = self.diff_panel.is_open() || self.diff_panel.close_file();
            if diff_open {
                self.diff_panel.close();
            }
            if status_pending
                || context_pending
                || stop_pending
                || diff_open
                || link_pending
                || preview_pending
            {
                self.notice = "This session has stopped.".to_owned();
                stopped = true;
            }
        }
        stopped
    }
}

pub(super) enum Step {
    Pass,
    Redraw,
    Exit,
}
