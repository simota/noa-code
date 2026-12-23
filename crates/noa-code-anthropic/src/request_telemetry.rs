use std::time::Instant;

use noa_code_core::{Block, ModelError, Request, Response, TokenUsage};
use serde_json::Value;

use crate::client::AnthropicClient;
use crate::stream::StreamMetadata;
use crate::{ApiRequestFinish, ApiRequestHeaders, ApiRequestStart, Connection};

pub(crate) struct TelemetryAttempt {
    pub(crate) headers: ApiRequestHeaders,
    effort: Option<String>,
    fast: bool,
    attempt: u32,
    started: Instant,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ResponseIds<'a> {
    pub(crate) request_id: Option<&'a str>,
    pub(crate) traceresponse: Option<&'a str>,
}

impl AnthropicClient {
    pub(crate) fn start_request_telemetry(
        &self,
        request: &Request<'_>,
        body: &Value,
        fast: bool,
        attempt: u32,
    ) -> Option<TelemetryAttempt> {
        let effort = body["output_config"]["effort"].as_str().map(str::to_owned);
        let started = Instant::now();
        let telemetry = self.telemetry.as_ref()?;
        let headers = telemetry.on_request_start(ApiRequestStart {
            model: self.wire_model(),
            request_class: self.request_class,
            system: request.system,
            body,
            is_direct: self.connection() == Connection::Direct,
            effort: effort.as_deref(),
            fast,
            attempt,
        });
        Some(TelemetryAttempt {
            headers,
            effort,
            fast,
            attempt,
            started,
        })
    }

    pub(crate) fn report_request_failure(
        &self,
        attempt: Option<&TelemetryAttempt>,
        ids: ResponseIds<'_>,
        error: &ModelError,
    ) {
        let (Some(telemetry), Some(ta)) = (&self.telemetry, attempt) else {
            return;
        };
        let (status_code, error_class) = classify_model_error(error);
        let message = error.to_string();
        telemetry.on_request_finish(ApiRequestFinish {
            model: self.wire_model(),
            request_class: self.request_class,
            effort: ta.effort.as_deref(),
            fast: ta.fast,
            attempt: ta.attempt,
            duration: ta.started.elapsed(),
            ttft: None,
            first_content: None,
            request_id: ids.request_id,
            client_request_id: ta.headers.client_request_id.as_deref(),
            request_body_id: &ta.headers.request_body_id,
            traceresponse: ids.traceresponse,
            span_id: ta.headers.span_id.as_deref(),
            message_id: None,
            stop_reason: None,
            stop_details: None,
            usage: None,
            response_text: None,
            has_tool_call: false,
            raw_response: None,
            status_code,
            error: Some(&message),
            error_class: Some(error_class),
        });
    }

    pub(crate) fn report_request_success(
        &self,
        attempt: Option<&TelemetryAttempt>,
        ids: ResponseIds<'_>,
        reply: &Response,
        usage: &TokenUsage,
        metadata: Option<&StreamMetadata>,
    ) {
        let (Some(telemetry), Some(ta)) = (&self.telemetry, attempt) else {
            return;
        };
        let response_text: String = reply
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let has_tool_call = reply
            .blocks
            .iter()
            .any(|block| matches!(block, Block::ToolCall { .. }));
        let ttft = metadata
            .and_then(|meta| meta.first_event_at)
            .map(|t| t.saturating_duration_since(ta.started));
        let first_content = metadata
            .and_then(|meta| meta.first_content_at)
            .map(|t| t.saturating_duration_since(ta.started));
        telemetry.on_request_finish(ApiRequestFinish {
            model: self.wire_model(),
            request_class: self.request_class,
            effort: ta.effort.as_deref(),
            fast: ta.fast || usage.fast,
            attempt: ta.attempt,
            duration: ta.started.elapsed(),
            ttft,
            first_content,
            request_id: ids.request_id,
            client_request_id: ta.headers.client_request_id.as_deref(),
            request_body_id: &ta.headers.request_body_id,
            traceresponse: ids.traceresponse,
            span_id: ta.headers.span_id.as_deref(),
            message_id: metadata.and_then(|meta| meta.message_id.as_deref()),
            stop_reason: metadata.and_then(|meta| meta.stop_reason.as_deref()),
            stop_details: metadata.and_then(|meta| meta.stop_details.as_ref()),
            usage: Some(usage),
            response_text: (!response_text.is_empty()).then_some(response_text.as_str()),
            has_tool_call,
            raw_response: metadata.map(|meta| &meta.raw_response),
            status_code: None,
            error: None,
            error_class: None,
        });
    }
}

fn classify_model_error(error: &ModelError) -> (Option<u16>, &'static str) {
    match error {
        ModelError::Http { status, .. } => {
            let class = match *status {
                401 | 403 => "auth_error",
                429 => "rate_limit",
                529 => "server_overload",
                500..=599 => "server_error",
                _ => "http_error",
            };
            (Some(*status), class)
        }
        ModelError::Transport(msg) => {
            if msg.contains("timeout") || msg.contains("within") {
                (None, "api_timeout")
            } else {
                (None, "transport_error")
            }
        }
        ModelError::Unavailable(_) => (None, "server_overload"),
        ModelError::ContextOverflow(_) => (Some(400), "context_overflow"),
        ModelError::Protocol(_) => (None, "protocol_error"),
        ModelError::BudgetExceeded => (None, "budget_exceeded"),
    }
}
