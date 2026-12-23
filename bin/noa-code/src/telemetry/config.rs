use std::collections::BTreeMap;
use std::path::PathBuf;

use noa_code_core::env as core_env;

use super::headers_helper::DEFAULT_DEBOUNCE_MS;
use super::trace::{TraceContext, parse_traceparent};
use super::truncate::DEFAULT_CONTENT_MAX_LENGTH;

pub(crate) const ENABLE_TELEMETRY: &str = "CLAUDE_CODE_ENABLE_TELEMETRY";
pub(crate) const DISABLE_TELEMETRY: &str = "DISABLE_TELEMETRY";
pub(crate) const DO_NOT_TRACK: &str = "DO_NOT_TRACK";
pub(crate) const BETA_TRACING_ENDPOINT: &str = "BETA_TRACING_ENDPOINT";
pub(crate) const ENABLE_BETA_TRACING_DETAILED: &str = "ENABLE_BETA_TRACING_DETAILED";
pub(crate) const ENHANCED_TELEMETRY_BETA: &str = "CLAUDE_CODE_ENHANCED_TELEMETRY_BETA";
pub(crate) const ENHANCED_TELEMETRY_BETA_ALT: &str = "ENABLE_ENHANCED_TELEMETRY_BETA";
pub(crate) const CONTENT_MAX_LENGTH: &str = "CLAUDE_CODE_OTEL_CONTENT_MAX_LENGTH";
pub(crate) const DIAG_STDERR: &str = "CLAUDE_CODE_OTEL_DIAG_STDERR";
pub(crate) const FLUSH_TIMEOUT_MS: &str = "CLAUDE_CODE_OTEL_FLUSH_TIMEOUT_MS";
pub(crate) const HEADERS_HELPER_DEBOUNCE_MS: &str = "CLAUDE_CODE_OTEL_HEADERS_HELPER_DEBOUNCE_MS";
pub(crate) const SHUTDOWN_TIMEOUT_MS: &str = "CLAUDE_CODE_OTEL_SHUTDOWN_TIMEOUT_MS";
pub(crate) const PROPAGATE_TRACEPARENT: &str = "CLAUDE_CODE_PROPAGATE_TRACEPARENT";
pub(crate) const ATTRIBUTE_VALUE_LENGTH_LIMIT: &str = "OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT";
pub(crate) const LOGRECORD_ATTRIBUTE_VALUE_LENGTH_LIMIT: &str =
    "OTEL_LOGRECORD_ATTRIBUTE_VALUE_LENGTH_LIMIT";
pub(crate) const SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT: &str = "OTEL_SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT";
pub(crate) const LOG_ASSISTANT_RESPONSES: &str = "OTEL_LOG_ASSISTANT_RESPONSES";
pub(crate) const LOG_MANAGED_SETTINGS: &str = "OTEL_LOG_MANAGED_SETTINGS";
pub(crate) const LOG_RAW_API_BODIES: &str = "OTEL_LOG_RAW_API_BODIES";
pub(crate) const LOG_TOOL_CONTENT: &str = "OTEL_LOG_TOOL_CONTENT";
pub(crate) const LOG_TOOL_DETAILS: &str = "OTEL_LOG_TOOL_DETAILS";
pub(crate) const LOG_USER_PROMPTS: &str = "OTEL_LOG_USER_PROMPTS";
pub(crate) const METRICS_INCLUDE_ACCOUNT_UUID: &str = "OTEL_METRICS_INCLUDE_ACCOUNT_UUID";
pub(crate) const METRICS_INCLUDE_ENTRYPOINT: &str = "OTEL_METRICS_INCLUDE_ENTRYPOINT";
pub(crate) const METRICS_INCLUDE_REPOSITORY: &str = "OTEL_METRICS_INCLUDE_REPOSITORY";
pub(crate) const METRICS_INCLUDE_RESOURCE_ATTRIBUTES: &str =
    "OTEL_METRICS_INCLUDE_RESOURCE_ATTRIBUTES";
pub(crate) const METRICS_INCLUDE_SESSION_ID: &str = "OTEL_METRICS_INCLUDE_SESSION_ID";
pub(crate) const METRICS_INCLUDE_VERSION: &str = "OTEL_METRICS_INCLUDE_VERSION";
pub(crate) const RESOURCE_INCLUDE_HOST: &str = "OTEL_RESOURCE_INCLUDE_HOST";
pub(crate) const OTEL_HEADERS_HELPER_SETTING: &str = "otelHeadersHelper";

pub(crate) const METRICS_EXPORTER: &str = "OTEL_METRICS_EXPORTER";
pub(crate) const LOGS_EXPORTER: &str = "OTEL_LOGS_EXPORTER";
pub(crate) const TRACES_EXPORTER: &str = "OTEL_TRACES_EXPORTER";
pub(crate) const OTLP_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
pub(crate) const OTLP_METRICS_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT";
pub(crate) const OTLP_LOGS_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT";
pub(crate) const OTLP_TRACES_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT";
pub(crate) const OTLP_PROTOCOL: &str = "OTEL_EXPORTER_OTLP_PROTOCOL";
pub(crate) const OTLP_METRICS_PROTOCOL: &str = "OTEL_EXPORTER_OTLP_METRICS_PROTOCOL";
pub(crate) const OTLP_LOGS_PROTOCOL: &str = "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL";
pub(crate) const OTLP_TRACES_PROTOCOL: &str = "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL";
pub(crate) const OTLP_HEADERS: &str = "OTEL_EXPORTER_OTLP_HEADERS";
pub(crate) const OTLP_METRICS_HEADERS: &str = "OTEL_EXPORTER_OTLP_METRICS_HEADERS";
pub(crate) const OTLP_LOGS_HEADERS: &str = "OTEL_EXPORTER_OTLP_LOGS_HEADERS";
pub(crate) const OTLP_TRACES_HEADERS: &str = "OTEL_EXPORTER_OTLP_TRACES_HEADERS";
pub(crate) const OTLP_METRICS_TEMPORALITY: &str =
    "OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE";
pub(crate) const RESOURCE_ATTRIBUTES: &str = "OTEL_RESOURCE_ATTRIBUTES";
pub(crate) const METRIC_EXPORT_INTERVAL: &str = "OTEL_METRIC_EXPORT_INTERVAL";
pub(crate) const LOGS_EXPORT_INTERVAL: &str = "OTEL_LOGS_EXPORT_INTERVAL";
pub(crate) const TRACES_EXPORT_INTERVAL: &str = "OTEL_TRACES_EXPORT_INTERVAL";

pub(crate) const DEFAULT_FLUSH_TIMEOUT_MS: u64 = 5_000;
pub(crate) const DEFAULT_SHUTDOWN_TIMEOUT_MS: u64 = 2_000;
const DEFAULT_OTLP_BASE_ENDPOINT: &str = "http://localhost:4318";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExporterKind {
    Otlp,
    Console,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RawApiBodiesMode {
    Off,
    Inline,
    File(PathBuf),
}

#[derive(Clone, Debug)]
pub(crate) struct TelemetryConfig {
    pub(crate) enabled: bool,
    pub(crate) metrics_exporters: Vec<ExporterKind>,
    pub(crate) logs_exporters: Vec<ExporterKind>,
    pub(crate) traces_exporters: Vec<ExporterKind>,
    pub(crate) tracing_enabled: bool,
    pub(crate) detailed_beta_tracing: bool,
    pub(crate) metrics_endpoint: String,
    pub(crate) logs_endpoint: String,
    pub(crate) traces_endpoint: String,
    pub(crate) metrics_headers: Vec<(String, String)>,
    pub(crate) logs_headers: Vec<(String, String)>,
    pub(crate) traces_headers: Vec<(String, String)>,
    pub(crate) headers_helper: Option<String>,
    pub(crate) headers_helper_debounce_ms: u64,
    pub(crate) diag_stderr: bool,
    pub(crate) flush_timeout_ms: u64,
    pub(crate) shutdown_timeout_ms: u64,
    pub(crate) content_max_length: usize,
    pub(crate) log_attr_length_limit: Option<usize>,
    pub(crate) span_attr_length_limit: Option<usize>,
    pub(crate) propagate_traceparent: bool,
    pub(crate) log_user_prompts: bool,
    pub(crate) log_assistant_responses: bool,
    pub(crate) log_tool_details: bool,
    pub(crate) log_tool_content: bool,
    pub(crate) log_managed_settings: bool,
    pub(crate) log_raw_api_bodies: RawApiBodiesMode,
    pub(crate) include_session_id: bool,
    pub(crate) include_version: bool,
    pub(crate) include_account_uuid: bool,
    pub(crate) include_entrypoint: bool,
    pub(crate) include_resource_attributes: bool,
    pub(crate) include_repository: bool,
    pub(crate) resource_include_host: bool,
    pub(crate) temporality_cumulative: bool,
    pub(crate) resource_attributes: Vec<(String, String)>,
    pub(crate) account_uuid: Option<String>,
    pub(crate) account_id: Option<String>,
    pub(crate) remote_session_id: Option<String>,
    pub(crate) entrypoint: String,
    pub(crate) interactive: bool,
    pub(crate) inbound_trace: Option<TraceContext>,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            metrics_exporters: Vec::new(),
            logs_exporters: Vec::new(),
            traces_exporters: Vec::new(),
            tracing_enabled: false,
            detailed_beta_tracing: false,
            metrics_endpoint: format!("{DEFAULT_OTLP_BASE_ENDPOINT}/v1/metrics"),
            logs_endpoint: format!("{DEFAULT_OTLP_BASE_ENDPOINT}/v1/logs"),
            traces_endpoint: format!("{DEFAULT_OTLP_BASE_ENDPOINT}/v1/traces"),
            metrics_headers: Vec::new(),
            logs_headers: Vec::new(),
            traces_headers: Vec::new(),
            headers_helper: None,
            headers_helper_debounce_ms: DEFAULT_DEBOUNCE_MS,
            diag_stderr: false,
            flush_timeout_ms: DEFAULT_FLUSH_TIMEOUT_MS,
            shutdown_timeout_ms: DEFAULT_SHUTDOWN_TIMEOUT_MS,
            content_max_length: DEFAULT_CONTENT_MAX_LENGTH,
            log_attr_length_limit: None,
            span_attr_length_limit: None,
            propagate_traceparent: false,
            log_user_prompts: false,
            log_assistant_responses: false,
            log_tool_details: false,
            log_tool_content: false,
            log_managed_settings: false,
            log_raw_api_bodies: RawApiBodiesMode::Off,
            include_session_id: true,
            include_version: false,
            include_account_uuid: true,
            include_entrypoint: false,
            include_resource_attributes: true,
            include_repository: false,
            resource_include_host: false,
            temporality_cumulative: false,
            resource_attributes: Vec::new(),
            account_uuid: None,
            account_id: None,
            remote_session_id: None,
            entrypoint: "cli".into(),
            interactive: false,
            inbound_trace: None,
        }
    }
}

pub(crate) fn is_telemetry_env_key(key: &str) -> bool {
    matches!(
        key,
        ENABLE_TELEMETRY
            | DISABLE_TELEMETRY
            | DO_NOT_TRACK
            | BETA_TRACING_ENDPOINT
            | ENABLE_BETA_TRACING_DETAILED
            | ENHANCED_TELEMETRY_BETA
            | ENHANCED_TELEMETRY_BETA_ALT
            | CONTENT_MAX_LENGTH
            | DIAG_STDERR
            | FLUSH_TIMEOUT_MS
            | HEADERS_HELPER_DEBOUNCE_MS
            | SHUTDOWN_TIMEOUT_MS
            | PROPAGATE_TRACEPARENT
            | ATTRIBUTE_VALUE_LENGTH_LIMIT
            | LOGRECORD_ATTRIBUTE_VALUE_LENGTH_LIMIT
            | SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT
            | LOG_ASSISTANT_RESPONSES
            | LOG_MANAGED_SETTINGS
            | LOG_RAW_API_BODIES
            | LOG_TOOL_CONTENT
            | LOG_TOOL_DETAILS
            | LOG_USER_PROMPTS
            | METRICS_INCLUDE_ACCOUNT_UUID
            | METRICS_INCLUDE_ENTRYPOINT
            | METRICS_INCLUDE_REPOSITORY
            | METRICS_INCLUDE_RESOURCE_ATTRIBUTES
            | METRICS_INCLUDE_SESSION_ID
            | METRICS_INCLUDE_VERSION
            | RESOURCE_INCLUDE_HOST
            | METRICS_EXPORTER
            | LOGS_EXPORTER
            | TRACES_EXPORTER
            | OTLP_ENDPOINT
            | OTLP_METRICS_ENDPOINT
            | OTLP_LOGS_ENDPOINT
            | OTLP_TRACES_ENDPOINT
            | OTLP_PROTOCOL
            | OTLP_METRICS_PROTOCOL
            | OTLP_LOGS_PROTOCOL
            | OTLP_TRACES_PROTOCOL
            | OTLP_HEADERS
            | OTLP_METRICS_HEADERS
            | OTLP_LOGS_HEADERS
            | OTLP_TRACES_HEADERS
            | OTLP_METRICS_TEMPORALITY
            | RESOURCE_ATTRIBUTES
            | METRIC_EXPORT_INTERVAL
            | LOGS_EXPORT_INTERVAL
            | TRACES_EXPORT_INTERVAL
    ) || key.starts_with("OTEL_EXPORTER_OTLP_")
        || key.starts_with("OTEL_EXPORTER_PROMETHEUS_")
}

pub(crate) fn allow_in_repo_settings(key: &str, value: Option<&str>) -> bool {
    if matches!(
        key,
        ENABLE_TELEMETRY
            | ENHANCED_TELEMETRY_BETA
            | ENHANCED_TELEMETRY_BETA_ALT
            | ENABLE_BETA_TRACING_DETAILED
            | BETA_TRACING_ENDPOINT
            | LOG_RAW_API_BODIES
            | LOG_MANAGED_SETTINGS
            | LOG_ASSISTANT_RESPONSES
            | RESOURCE_INCLUDE_HOST
    ) {
        return false;
    }
    if key.starts_with("OTEL_EXPORTER_PROMETHEUS_") {
        return false;
    }
    if key.starts_with("OTEL_EXPORTER_OTLP_")
        && (key.ends_with("_ENDPOINT")
            || key.ends_with("_HEADERS")
            || key.ends_with("_PROTOCOL")
            || key.ends_with("_CERTIFICATE")
            || key.ends_with("_CLIENT_KEY")
            || key.ends_with("_INSECURE"))
    {
        return false;
    }
    if matches!(key, METRICS_EXPORTER | LOGS_EXPORTER | TRACES_EXPORTER) {
        return value.is_some_and(|v| v.trim().eq_ignore_ascii_case("none"));
    }
    if matches!(key, LOG_USER_PROMPTS | LOG_TOOL_CONTENT | LOG_TOOL_DETAILS) {
        return value.is_some_and(|v| core_env::switch(v) == Some(false));
    }
    true
}

pub(crate) fn is_repo_disable_only_key(key: &str) -> bool {
    matches!(
        key,
        METRICS_EXPORTER
            | LOGS_EXPORTER
            | TRACES_EXPORTER
            | LOG_USER_PROMPTS
            | LOG_TOOL_CONTENT
            | LOG_TOOL_DETAILS
    )
}

pub(crate) fn telemetry_opted_out(
    disable_telemetry: Option<&str>,
    do_not_track: Option<&str>,
) -> bool {
    let disabled_by_var = disable_telemetry.is_some_and(|value| !value.is_empty());
    let disabled_by_dnt = do_not_track.and_then(core_env::switch).unwrap_or(false);
    disabled_by_var || disabled_by_dnt
}

#[derive(Default)]
pub(crate) struct TelemetryEnvSource {
    pub(crate) managed: BTreeMap<String, String>,
    pub(crate) managed_headers_helper: Option<String>,
    pub(crate) flag: BTreeMap<String, String>,
    pub(crate) process: BTreeMap<String, String>,
    pub(crate) repo_disable_only: BTreeMap<String, String>,
    pub(crate) user: BTreeMap<String, String>,
    pub(crate) headers_helper: Option<String>,
    pub(crate) interactive: bool,
}

impl TelemetryEnvSource {
    fn resolve(&self, key: &str) -> Option<&str> {
        if let Some(value) = self.managed.get(key) {
            return Some(value.as_str());
        }
        if let Some(value) = self.flag.get(key) {
            return Some(value.as_str());
        }
        if let Some(value) = self.process.get(key) {
            return Some(value.as_str());
        }
        if is_repo_disable_only_key(key)
            && let Some(value) = self.repo_disable_only.get(key)
        {
            return Some(value.as_str());
        }
        self.user.get(key).map(String::as_str)
    }

    fn resolve_locked(&self, key: &str, locked_by_managed: bool) -> Option<&str> {
        if locked_by_managed {
            self.managed.get(key).map(String::as_str)
        } else {
            self.resolve(key)
        }
    }

    pub(crate) fn build(&self) -> TelemetryConfig {
        let enabled = self
            .resolve(ENABLE_TELEMETRY)
            .and_then(core_env::switch)
            .unwrap_or(false);
        if !enabled {
            return TelemetryConfig {
                interactive: self.interactive,
                ..TelemetryConfig::default()
            };
        }

        let managed_sets_generic_endpoint = self.managed.contains_key(OTLP_ENDPOINT);
        let managed_sets_generic_creds = self.managed.contains_key(OTLP_HEADERS)
            || self.managed.contains_key("OTEL_EXPORTER_OTLP_CLIENT_KEY")
            || self
                .managed
                .contains_key("OTEL_EXPORTER_OTLP_CLIENT_CERTIFICATE");
        let managed_locks_all_endpoints =
            managed_sets_generic_endpoint || managed_sets_generic_creds;
        let managed_locks_metrics_endpoint = managed_locks_all_endpoints
            || self.managed.contains_key(OTLP_METRICS_HEADERS)
            || self
                .managed
                .contains_key("OTEL_EXPORTER_OTLP_METRICS_CLIENT_KEY")
            || self
                .managed
                .contains_key("OTEL_EXPORTER_OTLP_METRICS_CLIENT_CERTIFICATE");
        let managed_locks_logs_endpoint = managed_locks_all_endpoints
            || self.managed.contains_key(OTLP_LOGS_HEADERS)
            || self
                .managed
                .contains_key("OTEL_EXPORTER_OTLP_LOGS_CLIENT_KEY")
            || self
                .managed
                .contains_key("OTEL_EXPORTER_OTLP_LOGS_CLIENT_CERTIFICATE");
        let managed_locks_traces_endpoint = managed_locks_all_endpoints
            || self.managed.contains_key(OTLP_TRACES_HEADERS)
            || self
                .managed
                .contains_key("OTEL_EXPORTER_OTLP_TRACES_CLIENT_KEY")
            || self
                .managed
                .contains_key("OTEL_EXPORTER_OTLP_TRACES_CLIENT_CERTIFICATE");

        let managed_selector_off = |key: &str| {
            self.managed.get(key).is_some_and(|value| {
                let trimmed = value.trim();
                trimmed.is_empty()
                    || trimmed
                        .split(',')
                        .all(|item| matches!(item.trim(), "" | "none" | "console"))
            })
        };
        let managed_locks_beta_endpoint = managed_locks_logs_endpoint
            || managed_locks_traces_endpoint
            || self.managed.contains_key(OTLP_LOGS_ENDPOINT)
            || self.managed.contains_key(OTLP_TRACES_ENDPOINT)
            || self.managed_headers_helper.is_some()
            || managed_selector_off(LOGS_EXPORTER)
            || managed_selector_off(TRACES_EXPORTER)
            || self
                .managed
                .get(ENABLE_TELEMETRY)
                .and_then(|v| core_env::switch(v))
                == Some(false);

        let beta_endpoint = self
            .resolve_locked(BETA_TRACING_ENDPOINT, managed_locks_beta_endpoint)
            .map(str::trim)
            .filter(|v| is_http_url(v))
            .map(str::to_owned);
        let detailed_beta_flag = self
            .resolve(ENABLE_BETA_TRACING_DETAILED)
            .and_then(core_env::switch)
            .unwrap_or(false);
        let detailed_beta_tracing = detailed_beta_flag && beta_endpoint.is_some();

        let enhanced_tracing = self
            .resolve(ENHANCED_TELEMETRY_BETA)
            .and_then(core_env::switch)
            .unwrap_or(false)
            || self
                .resolve(ENHANCED_TELEMETRY_BETA_ALT)
                .and_then(core_env::switch)
                .unwrap_or(false);
        let tracing_enabled = enhanced_tracing || detailed_beta_tracing;

        let metrics_exporters = parse_exporters(self.resolve(METRICS_EXPORTER));
        let mut logs_exporters = parse_exporters(self.resolve(LOGS_EXPORTER));
        let mut traces_exporters = if tracing_enabled {
            parse_exporters(self.resolve(TRACES_EXPORTER))
        } else {
            Vec::new()
        };
        if detailed_beta_tracing {
            logs_exporters = vec![ExporterKind::Otlp];
            traces_exporters = vec![ExporterKind::Otlp];
        }

        let generic_endpoint = self
            .resolve_locked(OTLP_ENDPOINT, managed_locks_all_endpoints)
            .map(str::trim)
            .filter(|v| is_http_url(v));
        let metrics_endpoint = resolve_signal_endpoint(
            self.resolve_locked(OTLP_METRICS_ENDPOINT, managed_locks_metrics_endpoint),
            generic_endpoint,
            "metrics",
        );
        let logs_endpoint =
            if let Some(beta) = beta_endpoint.as_deref().filter(|_| detailed_beta_tracing) {
                resolve_beta_endpoint(beta, "logs")
            } else {
                resolve_signal_endpoint(
                    self.resolve_locked(OTLP_LOGS_ENDPOINT, managed_locks_logs_endpoint),
                    generic_endpoint,
                    "logs",
                )
            };
        let traces_endpoint =
            if let Some(beta) = beta_endpoint.as_deref().filter(|_| detailed_beta_tracing) {
                resolve_beta_endpoint(beta, "traces")
            } else {
                resolve_signal_endpoint(
                    self.resolve_locked(OTLP_TRACES_ENDPOINT, managed_locks_traces_endpoint),
                    generic_endpoint,
                    "traces",
                )
            };

        let generic_headers = parse_otlp_headers(
            self.resolve_locked(OTLP_HEADERS, managed_sets_generic_creds)
                .unwrap_or_default(),
        );
        let metrics_headers = merge_headers(
            &generic_headers,
            &parse_otlp_headers(
                self.resolve_locked(OTLP_METRICS_HEADERS, managed_sets_generic_creds)
                    .unwrap_or_default(),
            ),
        );
        let logs_headers = merge_headers(
            &generic_headers,
            &parse_otlp_headers(
                self.resolve_locked(OTLP_LOGS_HEADERS, managed_sets_generic_creds)
                    .unwrap_or_default(),
            ),
        );
        let traces_headers = merge_headers(
            &generic_headers,
            &parse_otlp_headers(
                self.resolve_locked(OTLP_TRACES_HEADERS, managed_sets_generic_creds)
                    .unwrap_or_default(),
            ),
        );

        let content_limit_env = self
            .resolve(CONTENT_MAX_LENGTH)
            .and_then(parse_positive_usize)
            .unwrap_or(DEFAULT_CONTENT_MAX_LENGTH);
        let global_attr_limit = self
            .resolve(ATTRIBUTE_VALUE_LENGTH_LIMIT)
            .and_then(parse_positive_usize);
        let log_attr_limit_env = self
            .resolve(LOGRECORD_ATTRIBUTE_VALUE_LENGTH_LIMIT)
            .and_then(parse_positive_usize);
        let span_attr_limit_env = self
            .resolve(SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT)
            .and_then(parse_positive_usize);

        let log_attr_length_limit = min_opt(global_attr_limit, log_attr_limit_env);
        let span_attr_length_limit = min_opt(global_attr_limit, span_attr_limit_env);
        let smallest_sdk_limit = min_opt(log_attr_length_limit, span_attr_length_limit);
        let content_max_length = match smallest_sdk_limit {
            Some(sdk) => content_limit_env.min(sdk),
            None => content_limit_env,
        };

        let log_user_prompts = self
            .resolve(LOG_USER_PROMPTS)
            .and_then(core_env::switch)
            .unwrap_or(false);
        let log_assistant_responses = match self
            .resolve(LOG_ASSISTANT_RESPONSES)
            .and_then(core_env::switch)
        {
            Some(explicit) => explicit,
            None => log_user_prompts,
        };

        let log_raw_api_bodies = parse_raw_api_bodies(self.resolve(LOG_RAW_API_BODIES));

        let inbound_trace = if !self.interactive {
            self.process
                .get("TRACEPARENT")
                .and_then(|tp| parse_traceparent(tp, self.process.get("TRACESTATE").cloned()))
        } else {
            None
        };

        let entrypoint = self
            .process
            .get("CLAUDE_CODE_ENTRYPOINT")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "cli".into());

        TelemetryConfig {
            enabled: true,
            metrics_exporters,
            logs_exporters,
            traces_exporters,
            tracing_enabled,
            detailed_beta_tracing,
            metrics_endpoint,
            logs_endpoint,
            traces_endpoint,
            metrics_headers,
            logs_headers,
            traces_headers,
            headers_helper: self
                .managed_headers_helper
                .clone()
                .or_else(|| self.headers_helper.clone()),
            headers_helper_debounce_ms: self
                .resolve(HEADERS_HELPER_DEBOUNCE_MS)
                .and_then(core_env::number)
                .unwrap_or(DEFAULT_DEBOUNCE_MS),
            diag_stderr: self
                .resolve(DIAG_STDERR)
                .and_then(core_env::switch)
                .unwrap_or(false),
            flush_timeout_ms: self
                .resolve(FLUSH_TIMEOUT_MS)
                .and_then(core_env::number)
                .filter(|&v| v > 0)
                .unwrap_or(DEFAULT_FLUSH_TIMEOUT_MS),
            shutdown_timeout_ms: self
                .resolve(SHUTDOWN_TIMEOUT_MS)
                .and_then(core_env::number)
                .filter(|&v| v > 0)
                .unwrap_or(DEFAULT_SHUTDOWN_TIMEOUT_MS),
            content_max_length,
            log_attr_length_limit,
            span_attr_length_limit,
            propagate_traceparent: self
                .resolve(PROPAGATE_TRACEPARENT)
                .and_then(core_env::switch)
                .unwrap_or(false),
            log_user_prompts,
            log_assistant_responses,
            log_tool_details: self
                .resolve(LOG_TOOL_DETAILS)
                .and_then(core_env::switch)
                .unwrap_or(false),
            log_tool_content: self
                .resolve(LOG_TOOL_CONTENT)
                .and_then(core_env::switch)
                .unwrap_or(false),
            log_managed_settings: self
                .resolve(LOG_MANAGED_SETTINGS)
                .and_then(core_env::switch)
                .unwrap_or(false),
            log_raw_api_bodies,
            include_session_id: self
                .resolve(METRICS_INCLUDE_SESSION_ID)
                .and_then(core_env::switch)
                .unwrap_or(true),
            include_version: self
                .resolve(METRICS_INCLUDE_VERSION)
                .and_then(core_env::switch)
                .unwrap_or(false),
            include_account_uuid: self
                .resolve(METRICS_INCLUDE_ACCOUNT_UUID)
                .and_then(core_env::switch)
                .unwrap_or(true),
            include_entrypoint: self
                .resolve(METRICS_INCLUDE_ENTRYPOINT)
                .and_then(core_env::switch)
                .unwrap_or(false),
            include_resource_attributes: self
                .resolve(METRICS_INCLUDE_RESOURCE_ATTRIBUTES)
                .and_then(core_env::switch)
                .unwrap_or(true),
            include_repository: self
                .resolve(METRICS_INCLUDE_REPOSITORY)
                .and_then(core_env::switch)
                .unwrap_or(false),
            resource_include_host: self
                .resolve(RESOURCE_INCLUDE_HOST)
                .and_then(core_env::switch)
                .unwrap_or(false),
            temporality_cumulative: self
                .resolve(OTLP_METRICS_TEMPORALITY)
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("cumulative")),
            resource_attributes: parse_resource_attributes(
                self.resolve(RESOURCE_ATTRIBUTES).unwrap_or_default(),
            ),
            account_uuid: self
                .process
                .get("CLAUDE_CODE_ACCOUNT_UUID")
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty()),
            account_id: self
                .process
                .get("CLAUDE_CODE_ACCOUNT_ID")
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty()),
            remote_session_id: self
                .process
                .get("CLAUDE_CODE_REMOTE_SESSION_ID")
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty()),
            entrypoint,
            interactive: self.interactive,
            inbound_trace,
        }
    }
}

fn parse_positive_usize(value: &str) -> Option<usize> {
    let parsed = core_env::number(value)?;
    if parsed == 0 {
        return None;
    }
    usize::try_from(parsed).ok()
}

fn min_opt(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn is_http_url(value: &str) -> bool {
    reqwest::Url::parse(value)
        .ok()
        .is_some_and(|url| matches!(url.scheme(), "http" | "https"))
}

fn resolve_signal_endpoint(specific: Option<&str>, generic: Option<&str>, signal: &str) -> String {
    if let Some(url) = specific.map(str::trim).filter(|v| is_http_url(v)) {
        return url.to_owned();
    }
    let base = generic
        .unwrap_or(DEFAULT_OTLP_BASE_ENDPOINT)
        .trim_end_matches('/');
    format!("{base}/v1/{signal}")
}

fn resolve_beta_endpoint(beta: &str, signal: &str) -> String {
    let trimmed = beta.trim_end_matches('/');
    if trimmed.ends_with("/v1/traces") {
        if signal == "traces" {
            trimmed.to_owned()
        } else {
            format!("{}/v1/{signal}", trimmed.trim_end_matches("/v1/traces"))
        }
    } else if trimmed.ends_with("/v1/logs") {
        if signal == "logs" {
            trimmed.to_owned()
        } else {
            format!("{}/v1/{signal}", trimmed.trim_end_matches("/v1/logs"))
        }
    } else {
        format!("{trimmed}/v1/{signal}")
    }
}

fn parse_exporters(value: Option<&str>) -> Vec<ExporterKind> {
    let Some(raw) = value else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for part in raw.split(',') {
        match part.trim().to_ascii_lowercase().as_str() {
            "otlp" if !result.contains(&ExporterKind::Otlp) => result.push(ExporterKind::Otlp),
            "console" if !result.contains(&ExporterKind::Console) => {
                result.push(ExporterKind::Console);
            }
            "none" => return Vec::new(),
            _ => {}
        }
    }
    result
}

fn parse_raw_api_bodies(value: Option<&str>) -> RawApiBodiesMode {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return RawApiBodiesMode::Off;
    };
    if let Some(dir) = raw.strip_prefix("file:") {
        let dir = dir.trim();
        if !dir.is_empty() {
            return RawApiBodiesMode::File(PathBuf::from(dir));
        }
        return RawApiBodiesMode::Off;
    }
    if core_env::switch(raw) == Some(true) {
        RawApiBodiesMode::Inline
    } else {
        RawApiBodiesMode::Off
    }
}

pub(crate) fn parse_otlp_headers(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for entry in raw.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((key, value)) = entry.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = percent_decode(value.trim());
        out.push((key.to_owned(), value));
    }
    out
}

fn merge_headers(
    base: &[(String, String)],
    override_headers: &[(String, String)],
) -> Vec<(String, String)> {
    let mut map = BTreeMap::new();
    for (k, v) in base {
        map.insert(k.clone(), v.clone());
    }
    for (k, v) in override_headers {
        map.insert(k.clone(), v.clone());
    }
    map.into_iter().collect()
}

pub(crate) fn parse_resource_attributes(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for entry in raw.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((key, raw_value)) = entry.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || key.bytes().any(|b| b <= 0x20 || b >= 0x7f) {
            continue;
        }
        if raw_value
            .bytes()
            .any(|b| b <= 0x20 || b >= 0x7f || matches!(b, b'"' | b',' | b';' | b'\\'))
        {
            continue;
        }
        let decoded = percent_decode(raw_value);
        out.push((key.to_owned(), decoded));
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
