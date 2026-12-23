use std::time::Instant;

use noa_code_core::{
    AdvisorUsage, Block, InferenceGeo, ModelError, ModelUpdate, Provider, Response, StopReason,
    TokenUsage, decode_tool_arguments,
};
use serde_json::{Value, json};

use noa_code_core::sse::SseEvent;

enum Partial {
    Text(String),
    ToolUse {
        id: String,
        name: String,
        json: String,
    },
    ServerToolUse {
        raw: Value,
        json: String,
    },
    Raw(Value),
}

#[derive(Default)]
pub struct Accumulator {
    blocks: Vec<Partial>,
    stop: Option<String>,
    stop_details: Option<Value>,
    message_id: Option<String>,
    message_model: Option<String>,
    first_event_at: Option<Instant>,
    first_content_at: Option<Instant>,
    finished: bool,
    uncached_input_tokens: Option<u64>,
    usage: TokenUsage,
    skip_damage_check: bool,
}

pub(crate) struct StreamMetadata {
    pub(crate) message_id: Option<String>,
    pub(crate) stop_reason: Option<String>,
    pub(crate) stop_details: Option<Value>,
    pub(crate) first_event_at: Option<Instant>,
    pub(crate) first_content_at: Option<Instant>,
    pub(crate) raw_response: Value,
}

impl Accumulator {
    pub fn without_damage_check() -> Self {
        Self {
            skip_damage_check: true,
            ..Self::default()
        }
    }

    pub fn finished(&self) -> bool {
        self.finished
    }

    pub fn apply(
        &mut self,
        event: &SseEvent,
        advisor_model: Option<&str>,
        on_update: &mut (dyn for<'a> FnMut(ModelUpdate<'a>) + Send),
    ) -> Result<(), ModelError> {
        let data: Value = serde_json::from_str(&event.data)
            .map_err(|e| ModelError::Protocol(format!("bad event JSON ({e}): {}", event.data)))?;
        if !self.skip_damage_check {
            check_event_name(event, &data)?;
        }
        if self.first_event_at.is_none() {
            self.first_event_at = Some(Instant::now());
        }
        match data["type"].as_str().unwrap_or(&event.event) {
            "message_start" => {
                if let Some(id) = data["message"]["id"].as_str() {
                    self.message_id = Some(id.to_owned());
                }
                if let Some(model) = data["message"]["model"].as_str() {
                    self.message_model = Some(model.to_owned());
                }
                self.update_usage(&data["message"]["usage"]);
            }
            "content_block_start" => {
                if self.first_content_at.is_none() {
                    self.first_content_at = Some(Instant::now());
                }
                let index = index_of(&data)?;
                if index != self.blocks.len() {
                    return Err(ModelError::Protocol(format!(
                        "unexpected content block index {index}, expected {}",
                        self.blocks.len()
                    )));
                }
                let block = &data["content_block"];
                let partial = match block["type"].as_str() {
                    Some("text") => {
                        let text = block["text"].as_str().unwrap_or("");
                        if !text.is_empty() {
                            on_update(ModelUpdate::Text(text));
                        }
                        Partial::Text(text.into())
                    }
                    Some("tool_use") => {
                        let name = str_field(block, "name")?;
                        on_update(ModelUpdate::ToolCall { name: &name });
                        Partial::ToolUse {
                            id: str_field(block, "id")?,
                            name,
                            json: String::new(),
                        }
                    }
                    Some("server_tool_use") => Partial::ServerToolUse {
                        raw: block.clone(),
                        json: String::new(),
                    },
                    _ => Partial::Raw(block.clone()),
                };
                self.blocks.push(partial);
                if block["type"] == "advisor_tool_result" {
                    on_update(ModelUpdate::ServerTool {
                        model: advisor_model,
                        block,
                    });
                }
            }
            "content_block_delta" => {
                let index = index_of(&data)?;
                let delta = &data["delta"];
                let Some(partial) = self.blocks.get_mut(index) else {
                    return Err(ModelError::Protocol(format!(
                        "delta for unknown block {index}"
                    )));
                };
                match (delta["type"].as_str(), partial) {
                    (Some("text_delta"), Partial::Text(text)) => {
                        let piece = delta["text"].as_str().unwrap_or("");
                        on_update(ModelUpdate::Text(piece));
                        text.push_str(piece);
                    }
                    (
                        Some("input_json_delta"),
                        Partial::ToolUse { json, .. } | Partial::ServerToolUse { json, .. },
                    ) => {
                        json.push_str(delta["partial_json"].as_str().unwrap_or(""));
                    }
                    (Some("thinking_delta"), Partial::Raw(raw)) => {
                        append_str(raw, "thinking", &delta["thinking"]);
                    }
                    (Some("signature_delta"), Partial::Raw(raw)) => {
                        append_str(raw, "signature", &delta["signature"]);
                    }
                    (Some("compaction_delta"), Partial::Raw(raw))
                        if raw["type"] == "compaction" =>
                    {
                        for field in ["content", "encrypted_content"] {
                            if delta[field].is_string() {
                                append_str(raw, field, &delta[field]);
                            }
                        }
                    }
                    (kind, _) => {
                        return Err(ModelError::Protocol(format!(
                            "delta {kind:?} does not fit block {index}"
                        )));
                    }
                }
            }
            "content_block_stop" => {
                if let Some(Partial::ServerToolUse { raw, .. }) = index_of(&data)
                    .ok()
                    .and_then(|index| self.blocks.get(index))
                    && super::advisor::is_advisor_call(raw)
                {
                    on_update(ModelUpdate::ServerTool {
                        model: advisor_model,
                        block: raw,
                    });
                }
            }
            "message_delta" => {
                self.update_usage(&data["usage"]);
                if let Some(reason) = data["delta"]["stop_reason"].as_str() {
                    self.stop = Some(reason.to_string());
                }
                if !data["delta"]["stop_details"].is_null() {
                    self.stop_details = Some(data["delta"]["stop_details"].clone());
                }
            }
            "message_stop" => self.finished = true,
            "error" => {
                let kind = data["error"]["type"].as_str().unwrap_or("error");
                let message = format!(
                    "{kind}: {}",
                    data["error"]["message"].as_str().unwrap_or("")
                );
                return Err(match kind {
                    "overloaded_error" | "api_error" | "rate_limit_error" | "timeout_error" => {
                        ModelError::Unavailable(message)
                    }
                    _ => ModelError::Protocol(message),
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn update_usage(&mut self, usage: &Value) {
        match usage["speed"].as_str() {
            Some("fast") => self.usage.fast = true,
            Some("standard") => self.usage.fast = false,
            _ => {}
        }
        if let Some(tokens) = usage["cache_creation"]["ephemeral_1h_input_tokens"].as_u64() {
            self.usage.one_hour_cache_write_input_tokens = Some(tokens);
        }
        if let Some(geo) = usage["inference_geo"]
            .as_str()
            .and_then(InferenceGeo::parse)
        {
            self.usage.inference_geo = Some(geo);
        }
        if let Some(requests) = usage["server_tool_use"]["web_search_requests"].as_u64() {
            self.usage.web_search_requests = Some(requests);
        }
        if let Some(iterations) = usage["iterations"].as_array() {
            self.usage.advisor_usage = iterations
                .iter()
                .filter(|iteration| iteration["type"] == "advisor_message")
                .filter_map(AdvisorUsage::from_json)
                .collect();
        }
        for (counter, key) in [
            (&mut self.uncached_input_tokens, "input_tokens"),
            (
                &mut self.usage.cache_read_input_tokens,
                "cache_read_input_tokens",
            ),
            (
                &mut self.usage.cache_write_input_tokens,
                "cache_creation_input_tokens",
            ),
            (&mut self.usage.output_tokens, "output_tokens"),
        ] {
            if let Some(value) = usage[key].as_u64() {
                *counter = Some(value);
            }
        }
    }

    fn token_usage(&self) -> TokenUsage {
        TokenUsage {
            input_tokens: self.uncached_input_tokens.and_then(|input| {
                input
                    .checked_add(self.usage.cache_read_input_tokens.unwrap_or_default())?
                    .checked_add(self.usage.cache_write_input_tokens.unwrap_or_default())
            }),
            ..self.usage.clone()
        }
    }

    pub fn finish(self) -> Result<(Response, TokenUsage), ModelError> {
        self.finish_with_metadata()
            .map(|(response, usage, _)| (response, usage))
    }

    pub(crate) fn finish_with_metadata(
        self,
    ) -> Result<(Response, TokenUsage, StreamMetadata), ModelError> {
        if !self.finished {
            return Err(ModelError::Transport(
                "stream ended before message_stop".into(),
            ));
        }
        let usage = self.token_usage();
        let uncached_input = self.uncached_input_tokens;
        let stop_reason = self.stop.clone();
        let stop_details = self.stop_details;
        let message_id = self.message_id;
        let message_model = self.message_model;
        let first_event_at = self.first_event_at;
        let first_content_at = self.first_content_at;
        let boundary = self.blocks.iter().rposition(is_fallback_block);
        let blocks = self
            .blocks
            .into_iter()
            .enumerate()
            .filter(|(i, p)| match boundary {
                Some(b) if *i < b => matches!(p, Partial::Text(_)) || is_fallback_block(p),
                _ => true,
            })
            .map(|(_, p)| into_block(p))
            .collect::<Result<Vec<_>, _>>()?;
        let stop = match stop_reason.as_deref() {
            Some("end_turn") | Some("stop_sequence") => StopReason::EndTurn,
            Some("tool_use") => StopReason::ToolUse,
            Some("compaction" | "pause_turn") => StopReason::Continue,
            Some("max_tokens") => StopReason::MaxTokens,
            Some("refusal") => StopReason::Refusal(
                stop_details
                    .as_ref()
                    .and_then(|details| details["category"].as_str())
                    .map(str::to_owned),
            ),
            Some("model_context_window_exceeded") => StopReason::ContextExceeded,
            Some(other) => StopReason::Other(other.to_string()),
            None => StopReason::Other("missing stop_reason".into()),
        };
        let raw_content: Vec<Value> = blocks.iter().filter_map(raw_response_block).collect();
        let raw_response = json!({
            "id": message_id,
            "type": "message",
            "role": "assistant",
            "model": message_model,
            "content": raw_content,
            "stop_reason": stop_reason,
            "usage": {
                "input_tokens": uncached_input,
                "output_tokens": usage.output_tokens,
                "cache_read_input_tokens": usage.cache_read_input_tokens,
                "cache_creation_input_tokens": usage.cache_write_input_tokens,
            }
        });
        let metadata = StreamMetadata {
            message_id,
            stop_reason,
            stop_details,
            first_event_at,
            first_content_at,
            raw_response,
        };
        let response = Response {
            blocks,
            stop,
            cached_input_tokens: usage.cache_read_input_tokens,
        };
        Ok((response, usage, metadata))
    }
}

fn raw_response_block(block: &Block) -> Option<Value> {
    match block {
        Block::Text(text) => Some(json!({"type": "text", "text": text})),
        Block::ToolCall { id, name, input } => {
            Some(json!({"type": "tool_use", "id": id, "name": name, "input": input}))
        }
        Block::Opaque { raw, .. } => Some(raw.clone()),
        Block::AdvisorCall { raw, .. } => Some(raw.clone()),
        _ => None,
    }
}

fn check_event_name(event: &SseEvent, data: &Value) -> Result<(), ModelError> {
    let well_formed =
        |name: &str| !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
    let damaged = match data["type"].as_str() {
        None => Some("is missing its type"),
        Some(kind) if !well_formed(kind) => Some("has a damaged type"),
        Some(kind) if !matches!(event.event.as_str(), "" | "message") && event.event != kind => {
            Some("has a name that does not match its type")
        }
        Some(_) => None,
    };
    match damaged {
        Some(problem) => Err(ModelError::Transport(format!(
            "damaged stream event: the event named {:?} {problem}",
            event.event
        ))),
        None => Ok(()),
    }
}

pub(super) fn replay_message(
    message: &Value,
    advisor_model: Option<&str>,
    on_update: &mut (dyn for<'a> FnMut(ModelUpdate<'a>) + Send),
) -> Result<(Response, TokenUsage), ModelError> {
    if message["type"] != "message" {
        return Err(ModelError::Protocol(
            "the non-streaming response is not a message".into(),
        ));
    }
    let mut events = vec![serde_json::json!({
        "type": "message_start",
        "message": {"usage": message["usage"]},
    })];
    for (index, block) in message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let mut start = block.clone();
        let input = match block["type"].as_str() {
            Some("tool_use" | "server_tool_use") => start
                .as_object_mut()
                .and_then(|fields| fields.insert("input".into(), serde_json::json!({}))),
            _ => None,
        };
        events.push(
            serde_json::json!({"type":"content_block_start","index":index,"content_block":start}),
        );
        if let Some(input) = input {
            events.push(serde_json::json!({
                "type": "content_block_delta",
                "index": index,
                "delta": {"type": "input_json_delta", "partial_json": input.to_string()},
            }));
        }
        events.push(serde_json::json!({"type":"content_block_stop","index":index}));
    }
    events.push(serde_json::json!({
        "type": "message_delta",
        "delta": {"stop_reason": message["stop_reason"], "stop_details": message["stop_details"]},
    }));
    events.push(serde_json::json!({"type": "message_stop"}));
    let mut accumulator = Accumulator::without_damage_check();
    for data in events {
        let event = SseEvent {
            event: String::new(),
            data: data.to_string(),
        };
        accumulator.apply(&event, advisor_model, on_update)?;
    }
    accumulator.finish()
}

pub(super) fn response_usage(raw: &Value) -> TokenUsage {
    let mut accumulator = Accumulator::default();
    accumulator.update_usage(raw);
    accumulator.token_usage()
}

fn is_fallback_block(partial: &Partial) -> bool {
    matches!(partial, Partial::Raw(raw) if raw["type"] == "fallback")
}

fn into_block(partial: Partial) -> Result<Block, ModelError> {
    Ok(match partial {
        Partial::Text(text) => Block::Text(text),
        Partial::ToolUse { id, mut name, json } => {
            name.truncate(super::bounded_tool_use_name(&name).len());
            Block::ToolCall {
                id,
                name,
                input: decode_tool_arguments(&json),
            }
        }
        Partial::ServerToolUse { mut raw, json } => {
            if !json.trim().is_empty() {
                raw["input"] = serde_json::from_str(&json).map_err(|error| {
                    ModelError::Protocol(format!("Invalid streamed server tool input: {error}"))
                })?;
            }
            Block::Opaque {
                provider: Provider::Anthropic,
                raw,
            }
        }
        Partial::Raw(raw) => Block::Opaque {
            provider: Provider::Anthropic,
            raw,
        },
    })
}

fn index_of(data: &Value) -> Result<usize, ModelError> {
    data["index"]
        .as_u64()
        .and_then(|i| usize::try_from(i).ok())
        .ok_or_else(|| ModelError::Protocol(format!("event without index: {data}")))
}

fn str_field(value: &Value, key: &str) -> Result<String, ModelError> {
    value[key]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| ModelError::Protocol(format!("block without {key}: {value}")))
}

fn append_str(raw: &mut Value, key: &str, piece: &Value) {
    let piece = piece.as_str().unwrap_or("");
    match &mut raw[key] {
        Value::String(current) => current.push_str(piece),
        other => *other = Value::String(piece.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_code_core::sse::SseDecoder;
    use serde_json::json;

    fn run(stream: &str) -> (Result<Response, ModelError>, String) {
        let (result, text) = run_with_usage(stream);
        (result.map(|(response, _)| response), text)
    }

    fn run_with_usage(stream: &str) -> (Result<(Response, TokenUsage), ModelError>, String) {
        let mut decoder = SseDecoder::default();
        let mut acc = Accumulator::default();
        let mut shown = String::new();
        for event in decoder.push(stream.as_bytes()) {
            if let Err(e) = event.and_then(|event| {
                acc.apply(&event, None, &mut |update| {
                    if let ModelUpdate::Text(text) = update {
                        shown.push_str(text);
                    }
                })
            }) {
                return (Err(e), shown);
            }
        }
        (acc.finish(), shown)
    }

    fn sse(events: &[Value]) -> String {
        events
            .iter()
            .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
            .collect()
    }

    #[test]
    fn a_complete_message_replays_into_the_same_response_as_its_stream() {
        let message = json!({
            "type": "message",
            "content": [
                {"type": "text", "text": "Checking."},
                {"type": "tool_use", "id": "toolu_1", "name": "read", "input": {"path": "a.rs"}},
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 12, "output_tokens": 7},
        });
        let mut shown = String::new();
        let (response, usage) = replay_message(&message, None, &mut |update| {
            if let ModelUpdate::Text(text) = update {
                shown.push_str(text);
            }
        })
        .unwrap();
        assert_eq!(shown, "Checking.");
        assert_eq!(response.stop, StopReason::ToolUse);
        assert_eq!(response.blocks[0], Block::Text("Checking.".into()));
        assert!(matches!(
            &response.blocks[1],
            Block::ToolCall { id, name, input, .. }
                if id == "toolu_1" && name == "read" && input["path"] == "a.rs"
        ));
        assert_eq!(usage.input_tokens, Some(12));
        assert_eq!(usage.output_tokens, Some(7));
        assert!(replay_message(&json!({"type":"error"}), None, &mut |_| {}).is_err());
    }

    #[test]
    fn a_refusal_carries_the_policy_category_from_its_stop_details() {
        let start = json!({"type":"message_start","message":{}});
        for (details, category) in [
            (
                json!({"type":"refusal","category":"cyber","explanation":"x"}),
                Some("cyber"),
            ),
            (
                json!({"type":"refusal","category":null,"explanation":null}),
                None,
            ),
            (Value::Null, None),
        ] {
            let (result, _) = run(&sse(&[
                start.clone(),
                json!({"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":details}}),
                json!({"type":"message_stop"}),
            ]));
            assert_eq!(
                result.unwrap().stop,
                StopReason::Refusal(category.map(str::to_owned))
            );
        }
        let message = json!({
            "type": "message",
            "content": [],
            "stop_reason": "refusal",
            "stop_details": {"type": "refusal", "category": "bio", "explanation": "x"},
            "usage": {"input_tokens": 1, "output_tokens": 0},
        });
        let (response, _) = replay_message(&message, None, &mut |_| {}).unwrap();
        assert_eq!(response.stop, StopReason::Refusal(Some("bio".into())));
    }

    #[test]
    fn a_tool_use_block_announces_its_tool_before_its_input_streams() {
        let mut acc = Accumulator::default();
        let mut updates = Vec::new();
        for event in SseDecoder::default().push(
            sse(&[
                json!({"type":"message_start","message":{}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"bash","input":{}}}),
            ])
            .as_bytes(),
        ) {
            acc.apply(&event.unwrap(), None, &mut |update| {
                if let ModelUpdate::ToolCall { name } = update {
                    updates.push(name.to_owned());
                }
            })
            .unwrap();
        }
        assert_eq!(updates, ["bash"]);
        assert!(!acc.finished());
    }

    #[test]
    fn damaged_or_missing_event_names_fail_the_stream_unless_the_check_is_off() {
        let start = json!({"type":"message_start","message":{}});
        for damaged in [
            format!("event: message_st\u{fffd}rt\ndata: {start}\n\n"),
            "event: content_block_delta\ndata: {\"index\":0}\n\n".to_owned(),
            "data: {\"type\":\"content_blo\u{fffd}k_delta\"}\n\n".to_owned(),
        ] {
            let (result, _) = run(&damaged);
            let error = result.unwrap_err();
            assert!(
                matches!(&error, ModelError::Transport(detail) if detail.starts_with("damaged stream event")),
                "{error}"
            );
            assert!(error.is_transient());
            let mut lenient = Accumulator::without_damage_check();
            for event in SseDecoder::default().push(damaged.as_bytes()) {
                if let Err(error) = lenient.apply(&event.unwrap(), None, &mut |_| {}) {
                    assert!(!error.to_string().contains("damaged"), "{error}");
                }
            }
        }
        let (result, _) = run(&sse(&[
            start,
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ]));
        assert!(result.is_ok());
        let unnamed = "data: {\"type\":\"ping\"}\n\n";
        assert!(
            run(unnamed)
                .0
                .is_err_and(|error| !error.to_string().contains("damaged"))
        );
    }

    #[test]
    fn advisor_activity_is_emitted_when_the_call_closes_and_the_result_starts() {
        let mut decoder = SseDecoder::default();
        let mut acc = Accumulator::default();
        let call =
            json!({"type":"server_tool_use","name":"advisor","id":"srvtoolu_fixture","input":{}});
        let result = json!({
            "type":"advisor_tool_result","tool_use_id":"srvtoolu_fixture",
            "content":{"type":"advisor_redacted_result","encrypted_content":"opaque"}
        });
        let mut updates = Vec::new();
        let mut capture = |update: ModelUpdate<'_>| match update {
            ModelUpdate::Text(_) => panic!("advisor activity is not assistant text"),
            ModelUpdate::ToolCall { .. } => panic!("advisor activity is not a client tool call"),
            ModelUpdate::ServerTool { model, block } => {
                updates.push((model.map(str::to_owned), block.clone()));
            }
        };
        for event in decoder.push(
            sse(&[
                json!({"type":"content_block_start","index":0,"content_block":call}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"content_block_start","index":1,"content_block":result}),
            ])
            .as_bytes(),
        ) {
            acc.apply(&event.unwrap(), Some("claude-opus-5-5"), &mut capture)
                .unwrap();
        }
        assert!(!acc.finished());
        assert_eq!(
            updates,
            [
                (Some("claude-opus-5-5".to_owned()), call),
                (Some("claude-opus-5-5".to_owned()), result),
            ]
        );
    }

    #[test]
    fn bounds_long_tool_names_without_changing_the_call_id_or_input() {
        let exact = "界".repeat(200);
        let long = format!("{exact}界");
        for name in [exact.as_str(), &long] {
            let stream = sse(&[
                json!({"type":"content_block_start","index":0,"content_block":{
                    "type":"tool_use","id":"lookup-id","name":name,"input":{}
                }}),
                json!({"type":"content_block_delta","index":0,"delta":{
                    "type":"input_json_delta","partial_json":"{\"query\":\"fixture\"}"
                }}),
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
                json!({"type":"message_stop"}),
            ]);
            let response = run(&stream).0.unwrap();
            assert_eq!(response.stop, StopReason::ToolUse);
            assert_eq!(
                response.blocks,
                [Block::ToolCall {
                    id: "lookup-id".into(),
                    name: exact.clone(),
                    input: json!({"query":"fixture"}),
                }]
            );
        }
    }

    #[test]
    fn cumulative_usage_preserves_late_counters_and_cache_writes() {
        let stream = sse(&[
            json!({"type":"message_start","message":{"usage":{
                "input_tokens":5,"cache_creation_input_tokens":300,"cache_read_input_tokens":900,"output_tokens":1,
                "speed":"fast","inference_geo":"us","cache_creation":{"ephemeral_1h_input_tokens":200,"ephemeral_5m_input_tokens":100}
            }}}),
            json!({"type":"message_delta","usage":{"output_tokens":10,"server_tool_use":{"web_search_requests":2}}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{
                "input_tokens":20,"cache_read_input_tokens":1200,"output_tokens":26,"server_tool_use":{"web_search_requests":3}
            }}),
            json!({"type":"message_stop"}),
        ]);
        let (result, _) = run_with_usage(&stream);
        let (response, usage) = result.unwrap();
        assert_eq!(response.cached_input_tokens, Some(1200));
        assert_eq!(
            usage,
            TokenUsage {
                input_tokens: Some(1520),
                cache_read_input_tokens: Some(1200),
                cache_write_input_tokens: Some(300),
                output_tokens: Some(26),
                web_search_requests: Some(3),
                fast: true,
                one_hour_cache_write_input_tokens: Some(200),
                inference_geo: Some(InferenceGeo::Us),
                ..TokenUsage::default()
            }
        );
    }

    #[test]
    fn compaction_summary_and_cache_usage_survive_the_stream() {
        let stream = sse(&[
            json!({"type":"message_start","message":{"usage":{"cache_read_input_tokens":2048}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"compaction","content":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"compaction_delta","content":"kept "}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"compaction_delta","content":"context"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"compaction_delta","content":null,"encrypted_content":"opaque"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"compaction"}}),
            json!({"type":"message_stop"}),
        ]);
        let (result, text) = run(&stream);
        let response = result.unwrap();
        assert_eq!(response.stop, StopReason::Continue);
        assert_eq!(response.cached_input_tokens, Some(2048));
        assert_eq!(
            response.blocks,
            [Block::Opaque {
                provider: Provider::Anthropic,
                raw: json!({"type":"compaction","content":"kept context","encrypted_content":"opaque"}),
            }]
        );
        assert!(text.is_empty());
    }

    #[test]
    fn text_thinking_and_tool_use_are_accumulated_in_order() {
        let stream = sse(&[
            json!({"type":"message_start","message":{"id":"m"}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hm"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"SIG"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Read"}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"ing."}}),
            json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"t1","name":"read","input":{}}}),
            json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}),
            json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"\"a.rs\"}"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
            json!({"type":"message_stop"}),
        ]);
        let (response, shown) = run(&stream);
        let response = response.unwrap();
        assert_eq!(shown, "Reading.");
        assert_eq!(response.stop, StopReason::ToolUse);
        assert_eq!(
            response.blocks,
            vec![
                Block::Opaque {
                    provider: Provider::Anthropic,
                    raw: json!({"type":"thinking","thinking":"hm","signature":"SIG"})
                },
                Block::Text("Reading.".into()),
                Block::ToolCall {
                    id: "t1".into(),
                    name: "read".into(),
                    input: json!({"path":"a.rs"})
                },
            ]
        );
    }

    #[test]
    fn text_in_the_block_start_is_displayed_with_subsequent_deltas() {
        let stream = sse(&[
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"前半"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"後半"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ]);
        let (response, shown) = run(&stream);
        assert_eq!(response.unwrap().blocks, [Block::Text("前半後半".into())]);
        assert_eq!(shown, "前半後半");
    }

    #[test]
    fn missing_or_repeated_block_indices_are_protocol_errors() {
        let block = |index| json!({"type":"content_block_start","index":index,"content_block":{"type":"text","text":""}});
        for indices in [[0, 2], [0, 0]] {
            let stream = sse(&[
                block(indices[0]),
                json!({"type":"content_block_stop","index":indices[0]}),
                block(indices[1]),
                json!({"type":"content_block_stop","index":indices[1]}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
                json!({"type":"message_stop"}),
            ]);
            assert!(
                matches!(run(&stream).0, Err(ModelError::Protocol(_))),
                "{indices:?}"
            );
        }
    }

    #[test]
    fn a_reply_cut_by_the_context_window_has_its_own_stop_reason() {
        let mut events = vec![
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial"}}),
            json!({"type":"content_block_stop","index":0}),
        ];
        events.push(
            json!({"type":"message_delta","delta":{"stop_reason":"model_context_window_exceeded"}}),
        );
        events.push(json!({"type":"message_stop"}));
        let response = run(&sse(&events)).0.unwrap();
        assert_eq!(response.stop, StopReason::ContextExceeded);
        assert_eq!(response.blocks, vec![Block::Text("partial".into())]);
    }

    #[test]
    fn unparseable_tool_input_is_marked_invalid() {
        let stream = sse(&[
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t","name":"bash"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"command\": \"ls"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"}}),
            json!({"type":"message_stop"}),
        ]);
        let response = run(&stream).0.unwrap();
        assert_eq!(response.stop, StopReason::MaxTokens);
        assert_eq!(
            response.blocks,
            vec![Block::ToolCall {
                id: "t".into(),
                name: "bash".into(),
                input: json!({"INVALID_JSON": "{\"command\": \"ls"})
            }]
        );
    }

    #[test]
    fn blocks_before_the_last_fallback_keep_only_text() {
        let stream = sse(&[
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"x"}}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":"partial"}}),
            json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"early","name":"bash"}}),
            json!({"type":"content_block_start","index":3,"content_block":{"type":"fallback","from":{"model":"a"},"to":{"model":"b"}}}),
            json!({"type":"content_block_start","index":4,"content_block":{"type":"tool_use","id":"late","name":"read"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
            json!({"type":"message_stop"}),
        ]);
        let blocks = run(&stream).0.unwrap().blocks;
        let kinds: Vec<String> = blocks
            .iter()
            .map(|b| match b {
                Block::Text(_) => "text".to_string(),
                Block::Image(_) => "image".to_string(),
                Block::Pdf(_) => "pdf".to_string(),
                Block::ToolCall { id, .. } => format!("tool:{id}"),
                Block::Opaque { raw, .. } | Block::AdvisorCall { raw, .. } => {
                    raw["type"].as_str().unwrap().to_string()
                }
                Block::ToolResult { .. } => "result".to_string(),
                Block::ModelContext(_) => "model context".to_string(),
                Block::AdvisorThinkingBinding(_) => "advisor thinking binding".to_string(),
            })
            .collect();
        assert_eq!(kinds, ["text", "fallback", "tool:late"]);
    }

    #[test]
    fn error_events_and_truncated_streams_are_classified_for_retry() {
        for kind in [
            "overloaded_error",
            "api_error",
            "rate_limit_error",
            "timeout_error",
        ] {
            let (result, _) = run(&sse(&[
                json!({"type":"error","error":{"type":kind,"message":"busy"}}),
            ]));
            let error = result.unwrap_err();
            assert!(
                matches!(&error, ModelError::Unavailable(m) if *m == format!("{kind}: busy")),
                "{error}"
            );
            assert!(error.is_transient());
        }

        let (result, _) = run(&sse(&[
            json!({"type":"error","error":{"type":"invalid_request_error","message":"bad"}}),
        ]));
        let error = result.unwrap_err();
        assert!(matches!(&error, ModelError::Protocol(m) if m == "invalid_request_error: bad"));
        assert!(!error.is_transient());

        let (result, _) = run(&sse(&[json!({"type":"message_start","message":{}})]));
        let error = result.unwrap_err();
        assert!(matches!(error, ModelError::Transport(_)));
        assert!(error.is_transient());
    }
}
