mod api_events;
mod api_span;
mod attributes;
mod clock;
mod collect;
pub(crate) mod config;
mod export;
pub(crate) mod headers_helper;
pub(crate) mod host;
mod interaction;
mod observer;
pub(crate) mod otlp;
mod propagation;
mod raw_bodies;
mod records;
pub(crate) mod redact;
mod session_events;
mod setup;
mod tool_details;
mod tool_events;
mod tool_spans;
pub(crate) mod trace;
pub(crate) mod truncate;
pub(crate) mod vcs;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use self::config::TelemetryConfig;
use self::headers_helper::OtelHeadersHelper;
use self::otlp::{KeyValue, LogRecordData, MetricSeries, SpanData};
use self::trace::TraceContext;
use self::vcs::RepositoryIdentity;

pub(crate) use records::{HookSpanRecord, ToolDecisionRecord, ToolTelemetryRecord};

const SCOPE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
pub(crate) struct Telemetry {
    inner: Option<Arc<TelemetryInner>>,
}

struct TelemetryInner {
    config: TelemetryConfig,
    session_id: RwLock<String>,
    user_id: String,
    start_time_unix_nano: u64,
    resource_attrs: Vec<KeyValue>,
    repository: Option<RepositoryIdentity>,
    terminal_type: Option<String>,
    user_system_prompt: Option<String>,
    user_system_prompt_emitted: AtomicBool,
    emitted_system_prompts: Mutex<BTreeSet<String>>,
    event_sequence: AtomicU64,
    interaction_sequence: AtomicU64,
    state: Mutex<TelemetryState>,
    active_trace: RwLock<ActiveTraceState>,
    headers_helper: Option<OtelHeadersHelper>,
    client: reqwest::Client,
    loopback_client: reqwest::Client,
}

#[derive(Default)]
struct ActiveTraceState {
    prompt_id: Option<String>,
    interaction: Option<ActiveInteraction>,
    tool_span: Option<TraceContext>,
    last_request_id: Option<String>,
}

#[derive(Clone)]
struct ActiveInteraction {
    context: TraceContext,
    parent_span_id: Option<String>,
    parent_source: &'static str,
    started_at: Instant,
    start_unix_nano: u64,
    prompt: String,
    sequence: u64,
}

#[derive(Default)]
struct TelemetryState {
    metrics: Vec<MetricSeries>,
    logs: Vec<LogRecordData>,
    spans: Vec<SpanData>,
    pending_requests: BTreeMap<String, PendingApiRequest>,
}

struct PendingApiRequest {
    start_unix_nano: u64,
    trace_id: String,
    span_id: String,
    parent_span_id: Option<String>,
    llm_context: &'static str,
    system_prompt: String,
    new_context: Option<String>,
    request_file: Option<String>,
}

impl Default for Telemetry {
    fn default() -> Self {
        Self::disabled()
    }
}
