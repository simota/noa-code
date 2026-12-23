use std::io::{self, Write};
use std::time::{Duration, Instant, SystemTime};

use noa_code_core::{Block, Message, Role, StopReason, TokenUsage};
use serde_json::{Value, json};

use super::content::{content_block, stop_reason, usage_json};
use super::{Format, Output};
use crate::managed_sessions::random_session_id;
use crate::model_controls::FastModeStatus;
use crate::wall_clock::utc_timestamp;

impl<W: Write> Output<W> {
    pub(crate) fn request(&mut self) {
        self.emit_init();
        self.turns += 1;
    }

    pub(crate) fn start_model_turn(&mut self) {
        self.fallback_model = None;
    }

    pub(crate) fn set_model(&mut self, model: &str) {
        self.model = model.to_owned();
        self.start_model_turn();
    }

    pub(crate) fn set_fast_mode_status(&mut self, status: FastModeStatus) {
        self.fast_mode_status = Some(status);
    }

    pub(crate) fn model_fallback(&mut self, from: &str, to: &str) {
        self.fallback_model = Some(to.to_owned());
        self.event(json!({
            "type": "system",
            "subtype": "model_fallback",
            "from_model": from,
            "to_model": to,
        }));
    }

    pub(crate) fn begin_input_turn(
        &mut self,
        uuid: Option<String>,
        replay: Option<Value>,
    ) -> io::Result<()> {
        let uuid = uuid.map_or_else(random_session_id, Ok)?;
        self.reset_turn_usage();
        self.pending_replay = replay.map(|content| {
            let mut event = json!({
                "type": "user",
                "uuid": uuid,
                "parent_tool_use_id": null,
                "isReplay": true,
                "message": {"role": "user", "content": content},
            });
            if let Some(timestamp) = utc_timestamp(SystemTime::now()) {
                event["timestamp"] = json!(timestamp);
            }
            event
        });
        self.input_uuid = Some(uuid);
        Ok(())
    }

    pub(crate) fn begin_background_turn(&mut self) {
        self.reset_turn_usage();
        self.input_uuid = None;
        self.pending_replay = None;
    }

    fn reset_turn_usage(&mut self) {
        self.created = Instant::now();
        self.api_duration = Duration::ZERO;
        self.turns = 0;
        self.usage = TokenUsage::default();
        self.latest_usage = TokenUsage::default();
    }

    pub(crate) fn replay_input(&mut self) -> io::Result<()> {
        if let Some(event) = self.pending_replay.take() {
            self.event(event);
        }
        self.error.take().map_or(Ok(()), Err)
    }

    pub(crate) fn discard_input_replay(&mut self) {
        self.pending_replay = None;
    }

    pub(crate) fn input_uuid(&self) -> Option<&str> {
        self.input_uuid.as_deref()
    }

    pub(crate) fn attempt(&mut self, duration: Duration) {
        self.api_duration += duration;
    }

    pub(crate) fn usage(&mut self, usage: &TokenUsage) {
        fn total(a: Option<u64>, b: Option<u64>) -> Option<u64> {
            match (a, b) {
                (Some(a), Some(b)) => Some(a.saturating_add(b)),
                _ => a.or(b),
            }
        }
        self.latest_usage = usage.clone();
        self.usage.input_tokens = total(self.usage.input_tokens, usage.input_tokens);
        self.usage.output_tokens = total(self.usage.output_tokens, usage.output_tokens);
        self.usage.cache_read_input_tokens = total(
            self.usage.cache_read_input_tokens,
            usage.cache_read_input_tokens,
        );
        self.usage.cache_write_input_tokens = total(
            self.usage.cache_write_input_tokens,
            usage.cache_write_input_tokens,
        );
    }

    pub(crate) fn partial_text(&mut self, text: &str) {
        if self.partial {
            self.event(json!({
                "type": "stream_event",
                "parent_tool_use_id": null,
                "event": {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": { "type": "text_delta", "text": text },
                },
            }));
        }
    }

    pub(crate) fn message(
        &mut self,
        message: &Message,
        stop: Option<&StopReason>,
        display: Option<&str>,
    ) {
        if !self.verbose {
            return;
        }
        let mut replacement = display;
        let content: Vec<Value> = message
            .blocks
            .iter()
            .filter_map(|block| {
                if display.is_some() && matches!(block, Block::Text(_)) {
                    replacement
                        .take()
                        .filter(|text| !text.is_empty())
                        .map(|text| json!({"type":"text", "text":text}))
                } else {
                    content_block(block)
                }
            })
            .collect();
        if content.is_empty() {
            return;
        }
        match message.role {
            Role::Assistant => self.event(json!({
                "type": "assistant",
                "parent_tool_use_id": null,
                "message": {
                    "type": "message",
                    "role": "assistant",
                    "model": self.fallback_model.as_deref().unwrap_or(&self.model),
                    "content": content,
                    "stop_reason": stop.and_then(stop_reason),
                    "stop_sequence": null,
                    "usage": usage_json(&self.latest_usage),
                },
            })),
            Role::User if !self.tool_responses.is_empty() => {
                for block in content {
                    let response = block["tool_use_id"]
                        .as_str()
                        .and_then(|id| self.tool_responses.remove(id));
                    let mut event = json!({
                        "type":"user",
                        "parent_tool_use_id":null,
                        "message":{"role":"user","content":[block]},
                    });
                    if let Some(response) = response {
                        event["tool_use_result"] = response;
                    }
                    self.event(event);
                }
            }
            Role::User => self.event(json!({
                "type": "user",
                "parent_tool_use_id": null,
                "message": { "role": "user", "content": content },
            })),
        }
    }

    pub(crate) fn api_error(&mut self, text: &str, kind: &str) {
        if !text.is_empty() {
            self.event(json!({
                "type": "assistant",
                "parent_tool_use_id": null,
                "error": kind,
                "is_api_error_message": true,
                "message": {
                    "type": "message",
                    "role": "assistant",
                    "model": "<synthetic>",
                    "content": [{"type": "text", "text": text}],
                    "stop_reason": "stop_sequence",
                    "stop_sequence": "",
                    "usage": usage_json(&TokenUsage::default()),
                },
            }));
        }
    }

    pub(crate) fn set_api_error_kind(&mut self, kind: &'static str) {
        self.api_error_kind = Some(kind);
    }

    pub(crate) fn record_tool_response(&mut self, id: &str, response: Value) {
        self.tool_responses.insert(id.to_owned(), response);
    }

    pub(crate) fn begin_clear_conversation(&mut self) -> io::Result<()> {
        let session = random_session_id()?;
        if self.input_uuid.is_none() {
            self.begin_input_turn(None, None)?;
        }
        self.spend.reset();
        if self.format == Format::StreamJson && self.verbose {
            let conversation = random_session_id()?;
            let mut reset = json!({
                "type": "conversation_reset",
                "trigger": "clear",
                "uuid": conversation,
                "new_conversation_id": conversation,
                "user_message_uuid": self.input_uuid,
            });
            if let Some(timestamp) = utc_timestamp(SystemTime::now()) {
                reset["timestamp"] = json!(timestamp);
            }
            self.event(reset);
            self.event(json!({
                "type": "system",
                "subtype": "background_tasks_changed",
                "tasks": [],
            }));
        }
        self.session_id = session;
        Ok(())
    }

    pub(crate) fn command_lifecycle(&mut self, uuid: &str, state: &str) {
        self.event(json!({"type":"command_lifecycle","command_uuid":uuid,"state":state}));
    }

    pub(crate) fn compact_boundary(&mut self, trigger: &str, pre_tokens: Option<u64>) {
        self.event(json!({
            "type": "system",
            "subtype": "compact_boundary",
            "compact_metadata": {"trigger": trigger, "pre_tokens": pre_tokens.unwrap_or_default()},
        }));
    }
}
