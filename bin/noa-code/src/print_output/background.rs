use std::io::Write;

use serde_json::json;

use super::Output;
use crate::wall_clock::TimeFormat;

pub(super) struct BackgroundSessionOutput {
    pub(super) show_turn_duration: bool,
    pub(super) time_format: TimeFormat,
    pub(super) goal_started_at_ms: Option<u64>,
}

impl<W: Write> Output<W> {
    pub(crate) fn peer_message(&mut self, sender: &str, text: &str) {
        let mut event = json!({
            "type": "system", "subtype": "peer_notification",
            "content": crate::peer_messaging::message_notice(sender, text),
        });
        if self.background_session.is_some() {
            event["peer_message"] = json!({"sender":sender, "text":text});
        }
        self.event(event);
    }

    pub(crate) fn enable_background_events(&mut self, time_format: TimeFormat) {
        self.background_session = Some(Box::new(BackgroundSessionOutput {
            show_turn_duration: true,
            time_format,
            goal_started_at_ms: None,
        }));
    }

    pub(crate) fn update_background_time_format(&mut self, time_format: TimeFormat) {
        if let Some(background) = &mut self.background_session {
            background.time_format = time_format;
        }
    }

    pub(crate) fn set_background_turn_duration(&mut self, enabled: bool, format: TimeFormat) {
        let background = self
            .background_session
            .as_mut()
            .expect("background session output");
        background.show_turn_duration = enabled;
        background.time_format = format;
    }

    pub(crate) fn goal_started_at(&mut self, started_at_ms: Option<u64>) {
        if let Some(background) = &mut self.background_session
            && background.goal_started_at_ms != started_at_ms
        {
            background.goal_started_at_ms = started_at_ms;
            self.event(
                json!({"type":"system","subtype":"goal_state","started_at_ms":started_at_ms}),
            );
        }
    }
}
