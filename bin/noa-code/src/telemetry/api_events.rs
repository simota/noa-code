use noa_code_anthropic::{ApiRequestFinish, RequestClass};
use noa_code_core::TokenUsage;
use serde_json::Value;

use super::PendingApiRequest;
use super::observer::{AnthropicTelemetry, speed_label};
use super::otlp::KeyValue;
use super::truncate::truncate_utf16;

impl AnthropicTelemetry {
    pub(super) fn record_api_error(&self, finish: &ApiRequestFinish<'_>, error: &str) {
        let duration_ms = finish.duration.as_millis() as i64;
        let speed = speed_label(finish);
        let mut attrs = vec![
            KeyValue::str("model", finish.model),
            KeyValue::str("error", error),
            KeyValue::int("duration_ms", duration_ms),
            KeyValue::int("attempt", finish.attempt as i64),
            KeyValue::str("speed", speed),
            KeyValue::str("query_source", self.query_source.clone()),
        ];
        if let Some(status) = finish.status_code {
            attrs.push(KeyValue::int("status_code", i64::from(status)));
        }
        if let Some(req_id) = finish.request_id {
            attrs.push(KeyValue::str("request_id", req_id));
        }
        if let Some(client_id) = finish.client_request_id {
            attrs.push(KeyValue::str("client_request_id", client_id));
        }
        if let Some(effort) = finish.effort {
            attrs.push(KeyValue::str("effort", effort));
        }
        self.inner.push_log_event("api_error", attrs);
    }

    pub(super) fn record_api_success(
        &self,
        finish: &ApiRequestFinish<'_>,
        pending: Option<&PendingApiRequest>,
    ) {
        let usage = finish.usage.cloned().unwrap_or_default();
        let tokens = crate::usage_view::counts(&usage);
        let cost_usd = self.pricing.request_cost(finish.model, &usage);
        self.record_usage_metrics(finish, tokens, cost_usd);
        self.record_request_event(finish, &usage, tokens, cost_usd);

        if finish.stop_reason == Some("refusal") {
            self.record_refusal(finish);
        }

        if let Some(text) = finish.response_text.filter(|t| !t.is_empty()) {
            self.record_assistant_response(finish, text);
        }

        if let Some(raw_response) = finish.raw_response {
            self.emit_raw_response_body(
                finish.request_body_id,
                finish.model,
                finish.request_id,
                finish.message_id,
                pending.and_then(|p| p.request_file.as_deref()),
                raw_response,
            );
        }
    }

    fn record_usage_metrics(
        &self,
        finish: &ApiRequestFinish<'_>,
        [uncached_input, output_tokens, cache_read, cache_creation]: [u64; 4],
        cost_usd: f64,
    ) {
        let metric_query_source = match finish.request_class {
            RequestClass::Main => "main",
            RequestClass::Subagent => "subagent",
            RequestClass::Compaction | RequestClass::Auxiliary => "auxiliary",
        };

        let mut metric_base = self.inner.standard_attributes(false);
        metric_base.push(KeyValue::str("model", finish.model));
        metric_base.push(KeyValue::str("query_source", metric_query_source));
        if finish.fast {
            metric_base.push(KeyValue::str("speed", "fast"));
        }
        if let Some(effort) = finish.effort {
            metric_base.push(KeyValue::str("effort", effort));
        }
        self.inner.push_double_metric(
            "claude_code.cost.usage",
            "USD",
            cost_usd,
            metric_base.clone(),
        );
        for (kind, count) in [
            ("input", uncached_input),
            ("output", output_tokens),
            ("cacheRead", cache_read),
            ("cacheCreation", cache_creation),
        ] {
            if count > 0 {
                let mut attrs = metric_base.clone();
                attrs.push(KeyValue::str("type", kind));
                self.inner.push_int_metric(
                    "claude_code.token.usage",
                    "tokens",
                    count as i64,
                    attrs,
                );
            }
        }
    }

    fn record_request_event(
        &self,
        finish: &ApiRequestFinish<'_>,
        usage: &TokenUsage,
        [uncached_input, output_tokens, cache_read, cache_creation]: [u64; 4],
        cost_usd: f64,
    ) {
        let duration_ms = finish.duration.as_millis() as i64;
        let speed = speed_label(finish);
        let cache_1h = usage.one_hour_cache_write_input_tokens.unwrap_or(0);
        let cache_5m = cache_creation.saturating_sub(cache_1h);
        let cost_usd_micros = (cost_usd * 1_000_000.0).round() as i64;

        let mut req_attrs = vec![
            KeyValue::str("model", finish.model),
            KeyValue::double("cost_usd", cost_usd),
            KeyValue::int("cost_usd_micros", cost_usd_micros),
            KeyValue::int("duration_ms", duration_ms),
            KeyValue::int("input_tokens", uncached_input as i64),
            KeyValue::int("output_tokens", output_tokens as i64),
            KeyValue::int("cache_read_tokens", cache_read as i64),
            KeyValue::int("cache_creation_tokens", cache_creation as i64),
            KeyValue::int("cache_creation_5m_tokens", cache_5m as i64),
            KeyValue::int("cache_creation_1h_tokens", cache_1h as i64),
            KeyValue::str("speed", speed),
            KeyValue::str("query_source", self.query_source.clone()),
        ];
        if let Some(ttft) = finish.ttft {
            req_attrs.push(KeyValue::int("ttft_ms", ttft.as_millis() as i64));
        }
        if let Some(req_id) = finish.request_id {
            req_attrs.push(KeyValue::str("request_id", req_id));
        }
        if let Some(client_id) = finish.client_request_id {
            req_attrs.push(KeyValue::str("client_request_id", client_id));
        }
        if let Some(effort) = finish.effort {
            req_attrs.push(KeyValue::str("effort", effort));
        }
        self.inner.push_log_event("api_request", req_attrs);
    }

    fn record_refusal(&self, finish: &ApiRequestFinish<'_>) {
        let speed = speed_label(finish);
        let category = finish
            .stop_details
            .and_then(|d| d.get("category"))
            .and_then(Value::as_str)
            .filter(|c| {
                matches!(
                    *c,
                    "cyber" | "bio" | "frontier_llm" | "reasoning_extraction"
                )
            });
        let has_explanation = finish
            .stop_details
            .and_then(|d| d.get("explanation"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        let mut ref_attrs = vec![
            KeyValue::str("model", finish.model),
            KeyValue::str("query_source", self.query_source.clone()),
            KeyValue::str("speed", speed),
            KeyValue::int("attempt", finish.attempt as i64),
            KeyValue::bool("server_fallback_hop", false),
            KeyValue::bool("has_category", category.is_some()),
            KeyValue::bool("has_explanation", has_explanation),
        ];
        if let Some(req_id) = finish.request_id {
            ref_attrs.push(KeyValue::str("request_id", req_id));
        }
        if let Some(effort) = finish.effort {
            ref_attrs.push(KeyValue::str("effort", effort));
        }
        if self.inner.config.log_tool_details
            && let Some(cat) = category
        {
            ref_attrs.push(KeyValue::str("category", cat));
        }
        self.inner.push_log_event("api_refusal", ref_attrs);
    }

    fn record_assistant_response(&self, finish: &ApiRequestFinish<'_>, text: &str) {
        let response_value = if self.inner.config.log_assistant_responses {
            truncate_utf16(text, self.inner.config.content_max_length).0
        } else {
            "<REDACTED>".to_owned()
        };
        let mut resp_attrs = vec![
            KeyValue::int("response_length", text.chars().count() as i64),
            KeyValue::str("response", response_value),
            KeyValue::str("model", finish.model),
            KeyValue::str("query_source", self.query_source.clone()),
        ];
        if let Some(req_id) = finish.request_id {
            resp_attrs.push(KeyValue::str("request_id", req_id));
        }
        self.inner.push_log_event("assistant_response", resp_attrs);
    }
}
