use std::collections::HashMap;

use noa_code_core::{ModelError, Response, TokenUsage};
use serde_json::Value;

use super::{decode, field, response_error};

#[derive(Default)]
pub(super) struct Stream {
    displayed: HashMap<(usize, usize, &'static str), String>,
}

impl Stream {
    pub(super) fn event(
        &mut self,
        data: &str,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<Option<(Response, TokenUsage)>, ModelError> {
        if data == "[DONE]" {
            return Err(ModelError::Transport(
                "OpenAI stream ended without a terminal response".into(),
            ));
        }
        let mut event: Value = serde_json::from_str(data)
            .map_err(|e| ModelError::Protocol(format!("invalid OpenAI stream JSON: {e}")))?;
        match field(&event, "type")? {
            kind @ ("response.output_text.delta" | "response.refusal.delta") => {
                let part = if kind == "response.refusal.delta" {
                    "refusal"
                } else {
                    "text"
                };
                let output = index(&event, "output_index")?;
                let content = index(&event, "content_index")?;
                let delta = field(&event, "delta")?;
                self.displayed
                    .entry((output, content, part))
                    .or_default()
                    .push_str(delta);
                on_text(delta);
                Ok(None)
            }
            kind @ ("response.completed" | "response.incomplete" | "response.failed") => {
                if kind.strip_prefix("response.") != event["response"]["status"].as_str() {
                    return Err(ModelError::Protocol(
                        "OpenAI terminal event does not match response status".into(),
                    ));
                }
                let body = event["response"].take();
                if body["status"] == "failed" {
                    return Err(response_error(&body["error"]));
                }
                let suffixes = self.undisplayed_text(&body)?;
                let response = decode(body, &mut |_| {})?;
                for text in suffixes {
                    on_text(&text);
                }
                Ok(Some(response))
            }
            "error" => Err(response_error(&event)),
            _ => Ok(None),
        }
    }

    fn undisplayed_text(&mut self, body: &Value) -> Result<Vec<String>, ModelError> {
        let mut suffixes = Vec::new();
        if let Some(output) = body["output"].as_array() {
            for (i, item) in output
                .iter()
                .enumerate()
                .filter(|(_, item)| item["type"] == "message")
            {
                if let Some(content) = item["content"].as_array() {
                    for (j, part) in content.iter().enumerate() {
                        let key = match part["type"].as_str() {
                            Some("output_text") => "text",
                            Some("refusal") => "refusal",
                            _ => continue,
                        };
                        let shown = self.displayed.remove(&(i, j, key)).unwrap_or_default();
                        let suffix = field(part, key)?.strip_prefix(&shown).ok_or_else(|| {
                            ModelError::Protocol(
                                "OpenAI text delta disagrees with terminal response".into(),
                            )
                        })?;
                        if !suffix.is_empty() {
                            suffixes.push(suffix.to_owned());
                        }
                    }
                }
            }
        }
        if !self.displayed.is_empty() {
            return Err(ModelError::Protocol(
                "OpenAI terminal response omitted streamed content".into(),
            ));
        }
        Ok(suffixes)
    }
}

fn index(event: &Value, key: &str) -> Result<usize, ModelError> {
    event[key]
        .as_u64()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| ModelError::Protocol(format!("invalid OpenAI stream field: {key}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_code_core::{Block, StopReason};
    use serde_json::json;

    #[test]
    fn deltas_are_displayed_once_and_only_the_terminal_event_commits_output() {
        let mut stream = Stream::default();
        let mut shown = String::new();
        for (kind, i, j, delta) in [
            ("response.output_text.delta", 1, 0, "日"),
            ("response.refusal.delta", 2, 0, "no"),
            ("response.output_text.delta", 1, 0, "本"),
        ] {
            let event = json!({"type":kind,"output_index":i,"content_index":j,"delta":delta});
            assert!(
                stream
                    .event(&event.to_string(), &mut |s| shown.push_str(s))
                    .unwrap()
                    .is_none()
            );
        }
        assert_eq!(shown, "日no本");
        let reasoning = json!({"type":"reasoning","encrypted_content":"opaque"});
        let body = json!({"status":"completed","output":[reasoning,
            {"type":"message","content":[{"type":"output_text","text":"日本語"},{"type":"output_text","text":"!"}]},
            {"type":"message","content":[{"type":"refusal","refusal":"no"}]}
        ]});
        let event = json!({"type":"response.completed","response":body});
        let response = stream
            .event(&event.to_string(), &mut |s| shown.push_str(s))
            .unwrap()
            .unwrap();
        assert_eq!(shown, "日no本語!");
        assert_eq!(response, decode(body, &mut |_| {}).unwrap());
        let (response, _) = response;
        assert_eq!(response.stop, StopReason::Refusal(None));
        assert_eq!(response.blocks[1], Block::Text("日本語".into()));
    }

    #[test]
    fn contradictions_and_missing_terminal_events_cannot_produce_a_response() {
        let mut stream = Stream::default();
        let delta = json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":"a"});
        for output in [
            json!([]),
            json!([{"type":"message","content":[{"type":"output_text","text":"b"}]}]),
        ] {
            stream.event(&delta.to_string(), &mut |_| {}).unwrap();
            let terminal = json!({"type":"response.completed","response":{"status":"completed","output":output}});
            assert!(matches!(
                stream.event(&terminal.to_string(), &mut |_| {}),
                Err(ModelError::Protocol(_))
            ));
        }
        let mismatched =
            json!({"type":"response.failed","response":{"status":"completed","output":[]}});
        assert!(matches!(
            stream.event(&mismatched.to_string(), &mut |_| {}),
            Err(ModelError::Protocol(_))
        ));
        assert!(
            stream
                .event("[DONE]", &mut |_| {})
                .unwrap_err()
                .is_transient()
        );
    }

    #[test]
    fn failed_streams_preserve_the_error_classification_after_partial_output() {
        for code in ["server_error", "context_length_exceeded", "invalid_value"] {
            let error = json!({"type":"error","code":code,"message":"synthetic failure"});
            let terminal =
                json!({"type":"response.failed","response":{"status":"failed","error":error}});
            for event in [&error, &terminal] {
                let mut stream = Stream::default();
                let partial = json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":"preview"});
                stream.event(&partial.to_string(), &mut |_| {}).unwrap();
                let err = stream.event(&event.to_string(), &mut |_| {}).unwrap_err();
                assert_eq!(err.is_transient(), code == "server_error");
                assert_eq!(
                    matches!(err, ModelError::ContextOverflow(_)),
                    code == "context_length_exceeded"
                );
            }
        }
    }
}
