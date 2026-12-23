use std::sync::atomic::Ordering;

use noa_code_anthropic::ApiRequestFinish;

use super::PendingApiRequest;
use super::clock::now_unix_nano;
use super::observer::{AnthropicTelemetry, safe_query_source, speed_label};
use super::otlp::{KeyValue, SpanData, SpanLinkData};
use super::trace::{self, parse_traceresponse};
use super::truncate::truncate_utf16;

impl AnthropicTelemetry {
    pub(super) fn record_request_span(
        &self,
        finish: &ApiRequestFinish<'_>,
        pending: Option<PendingApiRequest>,
    ) {
        let end_nano = now_unix_nano();
        let (
            trace_id,
            span_id,
            parent_span_id,
            start_nano,
            llm_context,
            system_prompt,
            new_context,
        ) = match pending {
            Some(p) => (
                p.trace_id,
                p.span_id,
                p.parent_span_id,
                p.start_unix_nano,
                p.llm_context,
                p.system_prompt,
                p.new_context,
            ),
            None => {
                let (tid, pid) = self.inner.current_parent_span();
                (
                    tid,
                    finish
                        .span_id
                        .map(str::to_owned)
                        .unwrap_or_else(|| trace::random_hex(8)),
                    pid,
                    end_nano.saturating_sub(finish.duration.as_nanos() as u64),
                    "standalone",
                    String::new(),
                    None,
                )
            }
        };
        let mut attrs = self.request_span_attributes(finish, llm_context);
        if self.inner.config.detailed_beta_tracing {
            self.push_beta_attributes(&mut attrs, finish, &system_prompt, new_context);
        }
        let links = finish
            .traceresponse
            .and_then(parse_traceresponse)
            .map(|(tid, sid)| SpanLinkData {
                trace_id: tid,
                span_id: sid,
            })
            .into_iter()
            .collect();
        self.inner.push_span(SpanData {
            trace_id,
            span_id,
            parent_span_id,
            name: "claude_code.llm_request".into(),
            start_time_unix_nano: start_nano,
            end_time_unix_nano: end_nano,
            attributes: attrs,
            events: Vec::new(),
            links,
            status_error: finish.error.map(str::to_owned),
        });
    }

    fn request_span_attributes(
        &self,
        finish: &ApiRequestFinish<'_>,
        llm_context: &str,
    ) -> Vec<KeyValue> {
        let duration_ms = finish.duration.as_millis() as i64;
        let speed = speed_label(finish);
        let mut attrs = self.inner.standard_attributes(true);
        attrs.push(KeyValue::str("span.type", "claude_code.llm_request"));
        attrs.push(KeyValue::str("model", finish.model));
        attrs.push(KeyValue::str("gen_ai.system", "anthropic"));
        attrs.push(KeyValue::str("gen_ai.request.model", finish.model));
        attrs.push(KeyValue::str(
            "query_source_safe",
            safe_query_source(&self.query_source),
        ));
        attrs.push(KeyValue::str("speed", speed));
        attrs.push(KeyValue::str("llm_request.context", llm_context));
        attrs.push(KeyValue::int("duration_ms", duration_ms));
        attrs.push(KeyValue::int("attempt", finish.attempt as i64));
        attrs.push(KeyValue::bool("success", finish.error.is_none()));
        if let Some(effort) = finish.effort {
            attrs.push(KeyValue::str("effort", effort));
        }
        if let Some(ttft) = finish.ttft {
            attrs.push(KeyValue::int("ttft_ms", ttft.as_millis() as i64));
        }
        if let Some(first_content) = finish.first_content {
            attrs.push(KeyValue::int(
                "first_content_ms",
                first_content.as_millis() as i64,
            ));
        }
        if let Some(usage) = finish.usage {
            let [uncached_input, output_tokens, cache_read, cache_creation] =
                crate::usage_view::counts(usage);
            attrs.push(KeyValue::int("input_tokens", uncached_input as i64));
            attrs.push(KeyValue::int("output_tokens", output_tokens as i64));
            attrs.push(KeyValue::int("cache_read_tokens", cache_read as i64));
            attrs.push(KeyValue::int(
                "cache_creation_tokens",
                cache_creation as i64,
            ));
        }
        if let Some(req_id) = finish.request_id {
            attrs.push(KeyValue::str("request_id", req_id));
            attrs.push(KeyValue::str("gen_ai.response.id", req_id));
        }
        if let Some(client_id) = finish.client_request_id {
            attrs.push(KeyValue::str("client_request_id", client_id));
        }
        if finish.has_tool_call {
            attrs.push(KeyValue::bool("response.has_tool_call", true));
        }
        if let Some(stop_reason) = finish.stop_reason {
            attrs.push(KeyValue::str("stop_reason", stop_reason));
            attrs.push(KeyValue::strings(
                "gen_ai.response.finish_reasons",
                vec![stop_reason.to_owned()],
            ));
        }
        if let Some(status) = finish.status_code {
            attrs.push(KeyValue::int("status_code", i64::from(status)));
        }
        if let Some(err) = finish.error {
            attrs.push(KeyValue::str("error", err));
        }
        if let Some(err_class) = finish.error_class {
            attrs.push(KeyValue::str("error_class", err_class));
        }
        attrs
    }

    fn push_beta_attributes(
        &self,
        attrs: &mut Vec<KeyValue>,
        finish: &ApiRequestFinish<'_>,
        system_prompt: &str,
        new_context: Option<String>,
    ) {
        attrs.push(KeyValue::str("query_source", self.query_source.clone()));
        if self.inner.config.log_user_prompts {
            if let Some(ctx) = new_context {
                let (bounded, _, _) = truncate_utf16(&ctx, self.inner.config.content_max_length);
                attrs.push(KeyValue::str("new_context", bounded));
            }
            if !system_prompt.is_empty() {
                let preview: String = system_prompt.chars().take(500).collect();
                attrs.push(KeyValue::str("system_prompt_preview", preview));
            }
            if let Some(user_sys) = &self.inner.user_system_prompt
                && !self
                    .inner
                    .user_system_prompt_emitted
                    .swap(true, Ordering::Relaxed)
            {
                let (bounded, _, _) =
                    truncate_utf16(user_sys, self.inner.config.content_max_length);
                attrs.push(KeyValue::str("user_system_prompt", bounded));
            }
            if let Some(text) = finish.response_text {
                let (bounded, _, _) = truncate_utf16(text, self.inner.config.content_max_length);
                attrs.push(KeyValue::str("response.model_output", bounded));
            }
        }
    }
}
