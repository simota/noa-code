use std::sync::Arc;

use noa_code_anthropic::{ApiRequestFinish, ApiRequestHeaders, ApiRequestStart, ApiTelemetry};
use serde_json::Value;

use super::clock::now_unix_nano;
use super::otlp::KeyValue;
use super::trace::{self, random_uuid_v4};
use super::truncate::truncate_utf16;
use super::{PendingApiRequest, Telemetry, TelemetryInner};
use crate::usage_view::Pricing;

pub(super) struct AnthropicTelemetry {
    pub(super) inner: Arc<TelemetryInner>,
    pub(super) query_source: String,
    pub(super) pricing: Pricing,
}

impl ApiTelemetry for AnthropicTelemetry {
    fn on_request_start(&self, start: ApiRequestStart<'_>) -> ApiRequestHeaders {
        let request_body_id = random_uuid_v4();
        let client_request_id = start.is_direct.then(random_uuid_v4);
        let (trace_id, parent_span_id, llm_context, base_flags, tracestate) = {
            let active = self.inner.active_trace.read().expect("active trace");
            if let Some(tool) = &active.tool_span {
                (
                    tool.trace_id.clone(),
                    Some(tool.span_id.clone()),
                    "tool",
                    tool.trace_flags,
                    tool.tracestate.clone(),
                )
            } else if let Some(interaction) = &active.interaction {
                (
                    interaction.context.trace_id.clone(),
                    Some(interaction.context.span_id.clone()),
                    "interaction",
                    interaction.context.trace_flags,
                    interaction.context.tracestate.clone(),
                )
            } else if let Some(inbound) = &self.inner.config.inbound_trace {
                (
                    inbound.trace_id.clone(),
                    Some(inbound.span_id.clone()),
                    "standalone",
                    inbound.trace_flags,
                    inbound.tracestate.clone(),
                )
            } else {
                (trace::random_hex(16), None, "standalone", 0x01, None)
            }
        };
        let span_id = trace::random_hex(8);
        let should_propagate = self.inner.config.tracing_enabled
            && (start.is_direct || self.inner.config.propagate_traceparent);
        let traceparent =
            should_propagate.then(|| format!("00-{trace_id}-{span_id}-{base_flags:02x}"));

        let request_file = self.emit_raw_request_body(&request_body_id, start.model, start.body);
        if self.inner.config.detailed_beta_tracing
            && self.inner.config.log_user_prompts
            && !start.system.is_empty()
        {
            let mut seen = self
                .inner
                .emitted_system_prompts
                .lock()
                .expect("emitted system prompts");
            if seen.insert(start.system.to_owned()) {
                let (bounded, truncated, original) =
                    truncate_utf16(start.system, self.inner.config.content_max_length);
                let mut attrs = vec![
                    KeyValue::str("system_prompt", bounded),
                    KeyValue::int("system_prompt_length", original as i64),
                ];
                if truncated {
                    attrs.push(KeyValue::bool("system_prompt_truncated", true));
                }
                self.inner.push_log_event("system_prompt", attrs);
            }
        }

        let new_context = (self.inner.config.detailed_beta_tracing
            && self.inner.config.log_user_prompts)
            .then(|| extract_last_user_context(start.body))
            .flatten();

        {
            let mut state = self.inner.state.lock().expect("telemetry state");
            state.pending_requests.insert(
                request_body_id.clone(),
                PendingApiRequest {
                    start_unix_nano: now_unix_nano(),
                    trace_id,
                    span_id: span_id.clone(),
                    parent_span_id,
                    llm_context,
                    system_prompt: start.system.to_owned(),
                    new_context,
                    request_file,
                },
            );
        }

        ApiRequestHeaders {
            traceparent,
            tracestate: should_propagate.then_some(tracestate).flatten(),
            client_request_id,
            request_body_id,
            span_id: Some(span_id),
        }
    }

    fn on_request_finish(&self, finish: ApiRequestFinish<'_>) {
        if let Some(request_id) = finish.request_id {
            self.inner
                .active_trace
                .write()
                .expect("active trace")
                .last_request_id = Some(request_id.to_owned());
        }
        let pending = self
            .inner
            .state
            .lock()
            .expect("telemetry state")
            .pending_requests
            .remove(finish.request_body_id);

        if let Some(error) = finish.error {
            self.record_api_error(&finish, error);
        } else {
            self.record_api_success(&finish, pending.as_ref());
        }

        if self.inner.config.tracing_enabled && !self.inner.config.traces_exporters.is_empty() {
            self.record_request_span(&finish, pending);
        }
    }
}

impl Telemetry {
    pub(crate) fn anthropic_observer(
        &self,
        query_source: &str,
        pricing: Pricing,
    ) -> Option<Arc<dyn ApiTelemetry>> {
        let inner = self.inner.clone()?;
        Some(Arc::new(AnthropicTelemetry {
            inner,
            query_source: query_source.to_owned(),
            pricing,
        }))
    }
}

fn extract_last_user_context(body: &Value) -> Option<String> {
    let messages = body.get("messages")?.as_array()?;
    let last = messages.iter().rev().find(|m| m["role"] == "user")?;
    if let Some(text) = last["content"].as_str() {
        return Some(text.to_owned());
    }
    let blocks = last["content"].as_array()?;
    let mut parts = Vec::new();
    for block in blocks {
        if let Some(text) = block["text"].as_str() {
            parts.push(text.to_owned());
        } else if let Some(content) = block["content"].as_str() {
            parts.push(content.to_owned());
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

pub(super) fn safe_query_source(source: &str) -> String {
    source.replace(':', ".")
}

pub(super) fn speed_label(finish: &ApiRequestFinish<'_>) -> &'static str {
    if finish.fast { "fast" } else { "normal" }
}
