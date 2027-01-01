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
        noa_code_core::claude_model_release(model).is_some_and(|(family, release)| match family {
            "opus" => release >= (4, 8),
            "sonnet" | "fable" => release >= (5, 0),
            _ => false,
        })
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

#[cfg(test)]
mod tests {
    use super::EndConversation;

    #[test]
    fn model_support_ignores_either_spelling_of_the_context_suffix() {
        for model in ["claude-opus-4-8", "claude-sonnet-5", "claude-fable-5-2"] {
            for suffix in ["", "[1m]", "[1M]"] {
                let model = format!("{model}{suffix}");
                assert!(EndConversation::supports_model(&model), "{model}");
            }
        }
        for model in [
            "claude-opus-4-7[1M]",
            "claude-haiku-5-5",
            "opus-5",
            "claude-opus",
        ] {
            assert!(!EndConversation::supports_model(model), "{model}");
        }
    }
}
