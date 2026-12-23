use std::time::Duration;

use noa_code_core::TokenUsage;
use serde_json::Value;

use crate::network::RequestClass;

pub struct ApiRequestStart<'a> {
    pub model: &'a str,
    pub request_class: RequestClass,
    pub system: &'a str,
    pub body: &'a Value,
    pub is_direct: bool,
    pub effort: Option<&'a str>,
    pub fast: bool,
    pub attempt: u32,
}

#[derive(Clone, Debug, Default)]
pub struct ApiRequestHeaders {
    pub traceparent: Option<String>,
    pub tracestate: Option<String>,
    pub client_request_id: Option<String>,
    pub request_body_id: String,
    pub span_id: Option<String>,
}

pub struct ApiRequestFinish<'a> {
    pub model: &'a str,
    pub request_class: RequestClass,
    pub effort: Option<&'a str>,
    pub fast: bool,
    pub attempt: u32,
    pub duration: Duration,
    pub ttft: Option<Duration>,
    pub first_content: Option<Duration>,
    pub request_id: Option<&'a str>,
    pub client_request_id: Option<&'a str>,
    pub request_body_id: &'a str,
    pub traceresponse: Option<&'a str>,
    pub span_id: Option<&'a str>,
    pub message_id: Option<&'a str>,
    pub stop_reason: Option<&'a str>,
    pub stop_details: Option<&'a Value>,
    pub usage: Option<&'a TokenUsage>,
    pub response_text: Option<&'a str>,
    pub has_tool_call: bool,
    pub raw_response: Option<&'a Value>,
    pub status_code: Option<u16>,
    pub error: Option<&'a str>,
    pub error_class: Option<&'a str>,
}

pub trait ApiTelemetry: Send + Sync {
    fn on_request_start(&self, start: ApiRequestStart<'_>) -> ApiRequestHeaders;
    fn on_request_finish(&self, finish: ApiRequestFinish<'_>);
}
