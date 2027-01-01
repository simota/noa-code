use super::*;
use crate::tui::RECALL_LIMIT_NOTICE;

impl View {
    pub(super) fn request_model_picker(
        &mut self,
        attached: &Attachment,
        choice: Option<crate::tui::SettingChoice>,
    ) {
        match attached.model_picker(choice) {
            Ok(id) => self.model_picker_request = Some(id),
            Err(error) => self.notice = error.to_string(),
        }
    }

    pub(super) fn receive_model_picker(
        &mut self,
        attached: &Attachment,
        response: &Value,
        mouse: Option<&crate::tui::mouse::Capture>,
    ) -> io::Result<()> {
        self.model_picker_request = None;
        if let Some(error) = response["error"].as_str() {
            self.notice = error.to_owned();
            return Ok(());
        }
        let reply = match ModelPickerReply::from_wire(&response["response"]) {
            Ok(reply) => reply,
            Err(error) => {
                self.notice = format!("Cannot display the model picker: {error}");
                return Ok(());
            }
        };
        match reply {
            ModelPickerReply::Menu(picker) if attached.pending_prompt().is_none() => {
                if let Some(choice) = crate::tui::read_model_setting(
                    || io::stderr().lock(),
                    "Model",
                    &picker,
                    mouse,
                    event::read,
                    ChatInput::default(),
                )? {
                    self.request_model_picker(attached, Some(choice));
                }
            }
            ModelPickerReply::Menu(_) => (),
            ModelPickerReply::Applied { message } => {
                self.push(&message, Color::Grey);
                self.notice.clear();
            }
        }
        Ok(())
    }

    pub(super) fn receive_recall(
        &mut self,
        response: &Value,
        recover_image: impl Fn(&Value) -> io::Result<QueuedDraft>,
    ) {
        self.recall_request = None;
        if let Some(error) = response["error"].as_str() {
            self.notice = error.to_owned();
            return;
        }
        let Some(entries) = response["response"]["recalled"].as_array() else {
            return;
        };
        let editor = self.chat_draft.as_mut().unwrap_or(&mut self.draft);
        let limited = response["response"]["imageLimitReached"] == true;
        if limited && entries.is_empty() {
            self.notice = RECALL_LIMIT_NOTICE.to_owned();
            return;
        }
        if entries.is_empty() {
            editor.recall(true);
            self.notice.clear();
            return;
        }
        let mut queued = Vec::with_capacity(entries.len());
        let mut failed = false;
        for entry in entries {
            if let Some(text) = entry.as_str() {
                queued.push(QueuedDraft::from_worker(text));
            } else {
                match recover_image(entry) {
                    Ok(draft) => queued.push(draft),
                    Err(_) => {
                        failed = true;
                        if let Some(text) = entry["text"].as_str() {
                            queued.push(QueuedDraft::from_worker(text));
                        }
                    }
                }
            }
        }
        if self.diff_panel.asked.is_none()
            && let Some(diff) =
                crate::review::PromptDiff::from_value(&response["response"]["recalledDiff"])
        {
            self.diff_panel.asked = Some(diff);
        }
        if !queued.is_empty() {
            editor.recall_queued(queued);
        }
        self.notice = if failed {
            "One or more queued images could not be restored."
        } else if limited {
            RECALL_LIMIT_NOTICE
        } else {
            "Queued input returned to the draft."
        }
        .to_owned();
    }

    pub(super) fn receive_events(
        &mut self,
        attached: &Attachment,
        events: Vec<Value>,
        mouse: Option<&crate::tui::mouse::Capture>,
    ) -> io::Result<()> {
        let mut refresh_saved_goal = false;
        for event in events {
            refresh_saved_goal |=
                event["subtype"] == "goal_status" || event["local_command"] == "goal";
            if event["type"] == "control_response"
                && self
                    .recall_request
                    .as_deref()
                    .is_some_and(|id| event["response"]["request_id"] == id)
            {
                self.receive_recall(&event["response"], |entry| {
                    attached.recalled_clipboard(entry)
                });
            } else if event["type"] == "control_response"
                && self
                    .model_picker_request
                    .as_deref()
                    .is_some_and(|id| event["response"]["request_id"] == id)
            {
                self.receive_model_picker(attached, &event["response"], mouse)?;
            } else {
                self.output(&event);
            }
        }
        if refresh_saved_goal && matches!(self.goal, GoalState::Unreported | GoalState::Saved) {
            self.goal = GoalState::from_saved(attached.saved()?.as_ref());
        }
        Ok(())
    }
}
