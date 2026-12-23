use super::*;

impl View {
    pub(super) fn refresh_focus(&mut self, attached: &Attachment) -> bool {
        if !self.focus.enabled() {
            return false;
        }
        let (content, error) = match attached.focus_content() {
            Ok(content) => (content, None),
            Err(error) => (None, Some(format!("Cannot read focus view: {error}"))),
        };
        let conversation_changed = self.focus_content != content;
        if conversation_changed && content.is_some() {
            self.focus_report = None;
            self.scroll.action = ScrollAction::End;
        }
        let changed = conversation_changed || self.focus_error != error;
        self.focus_content = content;
        self.focus_error = error;
        changed
    }

    pub(super) fn connect_side_questions(&mut self, attached: &Attachment) {
        if self.side_client.is_none()
            && let Ok(socket) = attached.side_question_socket()
        {
            self.side_client = Some(side_questions::Client::connect(socket));
        }
    }

    pub(super) fn side_question(&mut self, attached: &Attachment, question: &str) {
        self.connect_side_questions(attached);
        let action = if question.is_empty() {
            side_questions::Action::Reopen
        } else {
            side_questions::Action::Ask(question.to_owned())
        };
        self.side_dismissed = false;
        self.request_side_action(action);
    }

    pub(super) fn open_tasks(&mut self, attached: &Attachment) -> bool {
        self.connect_side_questions(attached);
        if self.side_client.is_none() {
            return false;
        }
        self.request_side_action(side_questions::Action::Tasks);
        true
    }

    pub(super) fn request_side_action(&mut self, action: side_questions::Action) {
        match self.send_side_action(action) {
            Ok(()) => {
                self.side_requested = true;
                self.notice.clear();
            }
            Err(error) => self.notice = error.to_string(),
        }
    }

    fn send_side_action(&self, action: side_questions::Action) -> io::Result<()> {
        self.side_client
            .as_ref()
            .ok_or_else(|| io::Error::other("Side questions are unavailable in this session."))?
            .send(
                action,
                self.task_panel.as_ref().and_then(tasks::Panel::subagent),
            )
    }

    pub(super) fn update_side_panel(&mut self) -> bool {
        let Some(client) = &mut self.side_client else {
            return false;
        };
        if !client.snapshots.has_changed().unwrap_or(true) {
            return false;
        }
        let Some(update) = client.snapshots.borrow_and_update().clone() else {
            return false;
        };
        match update {
            Ok(snapshot) => self.show_side_snapshot(snapshot),
            Err(error) => {
                let side_open = self.side_panel.take().is_some();
                let tasks_open = self.task_panel.take().is_some();
                if side_open || tasks_open || self.side_requested {
                    self.notice = error;
                }
                self.side_requested = false;
                self.side_client = None;
            }
        }
        true
    }

    pub(super) fn show_side_snapshot(&mut self, mut snapshot: Snapshot) {
        match snapshot.tasks.take() {
            Some(tasks) => {
                if let Some(panel) = &mut self.task_panel {
                    panel.update(tasks);
                } else {
                    self.task_panel = Some(tasks::Panel::new(tasks));
                }
            }
            None => self.task_panel = None,
        }
        if let Some(notice) = snapshot.notice.take() {
            self.notice = safe_text(&notice).replace(['\n', '\r'], " ");
        }
        if !snapshot.open || self.side_dismissed {
            self.side_panel = None;
            return;
        }
        self.side_requested = false;
        self.notice.clear();
        let live = snapshot
            .pending
            .as_ref()
            .map(|question| (question.clone(), "Waiting for the side answer…".to_owned()))
            .or_else(|| snapshot.error.clone());
        if self.side_panel.is_none() && snapshot.exchanges.is_empty() && live.is_none() {
            return;
        }
        let (panel, previous) = self.side_panel.get_or_insert_with(|| {
            (
                Panel::attached(
                    self.issue_host.clone(),
                    snapshot.exchanges.len(),
                    self.max_prose_width,
                ),
                Snapshot::default(),
            )
        });
        panel.set_live(live, snapshot.exchanges.len());
        *previous = snapshot;
    }

    pub(super) fn side_input(&mut self, input: Event, out: &mut impl Write) -> io::Result<bool> {
        if matches!(&input, Event::Key(key) if key.code == KeyCode::Left
            && key.kind != KeyEventKind::Release && key.modifiers.is_empty())
        {
            return Ok(true);
        }
        let (panel, snapshot) = self.side_panel.as_mut().expect("side question panel");
        let before = snapshot.exchanges.len();
        let exit = panel.attached_event(&mut snapshot.exchanges, input, out)?;
        if exit.is_some() {
            self.side_panel = None;
            self.side_dismissed = true;
            self.side_requested = false;
            if let Err(error) = self.send_side_action(side_questions::Action::Dismiss) {
                self.notice = error.to_string();
            }
        } else if snapshot.exchanges.len() != before
            && let Err(error) = self.send_side_action(side_questions::Action::Clear)
        {
            self.notice = error.to_string();
        }
        Ok(false)
    }

    pub(super) fn overlay(
        &mut self,
        attached: &Attachment,
        mouse: Option<&crate::tui::mouse::Capture>,
        (status, size): (&'static str, (u16, u16)),
        redraw: &mut bool,
        last_frame: &mut (&'static str, (u16, u16)),
    ) -> io::Result<Option<bool>> {
        if let Some((panel, snapshot)) = &mut self.side_panel {
            self.approval_buttons.clear();
            if *redraw || size != last_frame.1 {
                panel.write_screen(&snapshot.exchanges, &mut io::stderr().lock(), size)?;
                *last_frame = (status, size);
                *redraw = false;
            }
            if event::poll(Duration::from_millis(80))? {
                if self.side_input(event::read()?, &mut io::stderr().lock())? {
                    return Ok(Some(true));
                }
                *redraw = true;
            }
            return Ok(Some(false));
        }
        if let Some(panel) = &mut self.task_panel {
            self.approval_buttons.clear();
            if *redraw || size != last_frame.1 {
                panel.paint(&mut io::stderr().lock(), &self.notice, size)?;
                *last_frame = (status, size);
                *redraw = false;
            }
            if event::poll(Duration::from_millis(80))? {
                match panel.input(event::read()?, size) {
                    Some(tasks::Input::Detach) => return Ok(Some(true)),
                    Some(tasks::Input::Navigate(action)) => self.request_side_action(action),
                    Some(tasks::Input::Question(question)) => {
                        self.side_question(attached, &question)
                    }
                    Some(tasks::Input::Notice(notice)) => self.notice = notice.to_owned(),
                    None => {}
                }
                *redraw = true;
            }
            return Ok(Some(false));
        }
        let panel = if self.scroll_speed_panel.is_some() {
            &mut self.scroll_speed_panel
        } else {
            &mut self.context_panel
        };
        if let Some(active) = panel {
            self.approval_buttons.clear();
            if *redraw || size != last_frame.1 {
                active.draw(&mut io::stderr().lock(), size)?;
                *last_frame = (status, size);
                *redraw = false;
            }
            if event::poll(Duration::from_millis(80))? {
                if !active.input(event::read()?, mouse)? {
                    *panel = None;
                }
                *redraw = true;
            }
            return Ok(Some(false));
        }
        Ok(None)
    }
}
