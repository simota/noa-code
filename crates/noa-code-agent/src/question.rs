use async_trait::async_trait;
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

pub struct AskUser(pub fn(&str) -> Result<String, String>);

#[async_trait]
impl Tool for AskUser {
    fn requires_serial_execution(&self) -> bool {
        true
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ask_user".into(),
            description: "Ask one focused question when required information is unavailable."
                .into(),
            input_schema: json!({
                "type":"object", "properties":{"question":{"type":"string","minLength":1,"maxLength":500}},
                "required":["question"], "additionalProperties":false,
            }),
        }
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        let Some(fields) = input.as_object().filter(|fields| fields.len() == 1) else {
            return ToolOutput::error("provide one question");
        };
        let Some(question) = fields
            .get("question")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty() && text.chars().take(501).count() <= 500)
        else {
            return ToolOutput::error("question must contain 1 to 500 characters");
        };
        match (self.0)(question) {
            Ok(answer) => ToolOutput::ok(answer),
            Err(error) => ToolOutput::error(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn asks_one_nonempty_question_and_returns_the_response() {
        let ask = AskUser(|question| {
            assert_eq!(question, "What size?");
            Ok("small".into())
        });
        let context = ToolContext { cwd: ".".into() };
        assert_eq!(
            ask.run(json!({"question":" What size? "}), &context).await,
            ToolOutput::ok("small")
        );
        assert!(
            ask.run(json!({"question":" ", "extra":true}), &context)
                .await
                .is_error
        );
    }
}
