use std::sync::Arc;

use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec, async_trait};
use serde_json::{Value, json};

use crate::tui::permission_notifications::PermissionNotifications;

pub(crate) const NAME: &str = "PushNotification";
pub(crate) const DISABLE_PRESENCE_CHECK: &str = "CLAUDE_CODE_DISABLE_NOTIFICATION_PRESENCE_CHECK";

pub(crate) struct PushNotification {
    pub(crate) notifications: Arc<PermissionNotifications>,
    pub(crate) presence_check: bool,
}

#[derive(Debug, PartialEq)]
enum Delivery {
    Sent,
    Present,
    Disabled,
}

fn delivery(presence_check: bool, present: bool, channel_enabled: bool) -> Delivery {
    if !channel_enabled {
        Delivery::Disabled
    } else if presence_check && present {
        Delivery::Present
    } else {
        Delivery::Sent
    }
}

#[async_trait]
impl Tool for PushNotification {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Send a desktop notification to the user from this local session, for example when a long task finishes or a decision is needed and the user may have looked away. Keep the message short. The notification is skipped while the user is focused on the terminal.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {"message": {"type": "string", "minLength": 1}},
                "required": ["message"],
                "additionalProperties": false
            }),
        }
    }

    async fn run(&self, input: Value, _cx: &ToolContext) -> ToolOutput {
        let Some(message) = input["message"].as_str().map(str::trim) else {
            return ToolOutput::error("Expected a message.");
        };
        if message.is_empty() {
            return ToolOutput::error("The notification message cannot be empty.");
        }
        let channel = self.notifications.channel();
        let present = crate::tui::terminal_events::terminal_reports_focus();
        match delivery(
            self.presence_check,
            present,
            channel != crate::tui::notification_channel::NotificationChannel::None,
        ) {
            Delivery::Sent => {
                channel.send(message);
                ToolOutput::ok("Desktop notification sent.")
            }
            Delivery::Present => ToolOutput::ok(
                "Notification skipped: the user is focused on the terminal and will see the message.",
            ),
            Delivery::Disabled => {
                ToolOutput::ok("Notification skipped: terminal notifications are disabled.")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_suppresses_the_notification_unless_the_check_is_disabled() {
        assert_eq!(delivery(true, true, true), Delivery::Present);
        assert_eq!(delivery(false, true, true), Delivery::Sent);
        assert_eq!(delivery(true, false, true), Delivery::Sent);
        assert_eq!(delivery(false, false, false), Delivery::Disabled);
    }
}
