use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use noa_code_core::{Message, StopReason, Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

use crate::Outcome;

pub const CONVERSATION_CLOSED: &str =
    "This conversation is closed. Use /clear or /resume to continue.";

#[derive(Clone, Default)]
pub struct EndConversation(Arc<AtomicBool>);

impl EndConversation {
    pub const NAME: &str = "EndConversation";

    pub fn set_enabled(&self, enabled: bool) {
        self.0.store(enabled, Ordering::Relaxed);
    }

    pub fn supports_model(model: &str) -> bool {
        let model = model.strip_suffix("[1m]").unwrap_or(model);
        let mut parts = model.split('-');
        if parts.next() != Some("claude") {
            return false;
        }
        let minimum = match parts.next() {
            Some("opus") => (4, 8),
            Some("sonnet" | "fable") => (5, 0),
            _ => return false,
        };
        let Some(major) = parts.next().and_then(|major| major.parse::<u16>().ok()) else {
            return false;
        };
        let minor = parts
            .next()
            .and_then(|minor| minor.parse::<u16>().ok())
            .unwrap_or(0);
        (major, minor) >= minimum
    }
}

#[async_trait]
impl Tool for EndConversation {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: Self::NAME.into(),
            description: "Close the current conversation. Use only if the user explicitly asked to end it and confirmed after you asked, or if the user keeps directing abuse at you after a clear warning and an attempt to redirect them. Frustration, profanity, failed tasks and unsafe requests do not justify closing a conversation. Explain the reason to the user before calling this tool. Call it alone.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {"reason": {"type": "string", "description": "Optional reason for closing"}},
                "additionalProperties": false
            }),
        }
    }

    fn available(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn must_be_called_alone(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        if !input.as_object().is_some_and(|fields| {
            fields
                .iter()
                .all(|(key, value)| key == "reason" && value.is_string())
        }) {
            return ToolOutput::rejected("Expected an object with an optional reason string.");
        }
        ToolOutput::ok(CONVERSATION_CLOSED)
    }
}

pub fn is_conversation_ended(reason: &StopReason) -> bool {
    matches!(reason, StopReason::Other(reason) if reason == "conversation_ended")
}

pub(super) fn stop() -> StopReason {
    StopReason::Other("conversation_ended".into())
}

pub(super) fn outcome(messages: Vec<Message>) -> Outcome {
    Outcome {
        stop: stop(),
        final_text: CONVERSATION_CLOSED.into(),
        messages,
    }
}
