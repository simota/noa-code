use super::trace;
use std::path::Path;

use noa_code_core::mcp_tool_server;

use super::clock::now_unix_nano;
use super::otlp::{KeyValue, SpanData};
use super::records::{HookSpanRecord, ToolDecisionRecord, ToolTelemetryRecord};
use super::tool_details::build_tool_parameters;
use super::truncate::{truncate_tool_input, truncate_utf16};
use super::{Telemetry, TelemetryInner};

impl TelemetryInner {
    fn reported_tool_name<'a>(&self, name: &'a str) -> &'a str {
        if mcp_tool_server(name).is_some() && !self.config.log_tool_details {
            "mcp_tool"
        } else {
            name
        }
    }

    fn last_request_id(&self) -> Option<String> {
        self.active_trace
            .read()
            .expect("active trace")
            .last_request_id
            .clone()
    }
}

impl Telemetry {
    pub(crate) fn record_tool_decision(&self, record: ToolDecisionRecord<'_>) {
        let Some(inner) = &self.inner else {
            return;
        };
        let is_mcp = mcp_tool_server(record.tool_name).is_some();
        let tool_source = if is_mcp { "mcp" } else { "builtin" };
        let reported_name = inner.reported_tool_name(record.tool_name);
        let request_id = inner.last_request_id();
        let mut attrs = vec![
            KeyValue::str("tool_name", reported_name),
            KeyValue::str("tool_use_id", record.tool_use_id),
            KeyValue::str("decision", record.decision),
            KeyValue::str("tool_source", tool_source),
            KeyValue::str("source", record.source),
            KeyValue::str("permission_mode", record.permission_mode),
        ];
        if let Some(req_id) = request_id {
            attrs.push(KeyValue::str("request_id", req_id));
        }
        if inner.config.log_tool_details
            && let Some(params) = build_tool_parameters(record.tool_name, record.input, None, None)
        {
            attrs.push(KeyValue::str("tool_parameters", params));
        }
        inner.push_log_event("tool_decision", attrs);

        let canonical_edit = match record.tool_name {
            "edit" | "Edit" => Some("Edit"),
            "write" | "Write" => Some("Write"),
            "NotebookEdit" => Some("NotebookEdit"),
            _ => None,
        };
        if let Some(edit_name) = canonical_edit {
            let mut m_attrs = inner.standard_attributes(false);
            m_attrs.push(KeyValue::str("tool_name", edit_name));
            m_attrs.push(KeyValue::str("decision", record.decision));
            m_attrs.push(KeyValue::str("source", record.source));
            m_attrs.push(KeyValue::str(
                "language",
                language_from_path(record.file_path),
            ));
            inner.push_int_metric("claude_code.code_edit_tool.decision", "", 1, m_attrs);
        }
    }

    pub(crate) fn record_tool_result(&self, record: ToolTelemetryRecord<'_>) {
        let Some(inner) = &self.inner else {
            return;
        };
        let is_mcp = mcp_tool_server(record.tool_name).is_some();
        let reported_name = inner.reported_tool_name(record.tool_name);
        let request_id = inner.last_request_id();
        let input_bytes = serde_json::to_string(record.input)
            .map(|s| s.len())
            .unwrap_or_default();
        let result_bytes = record.output_content.len();
        let duration_ms = record.duration.as_millis() as i64;
        let error_type = record
            .is_error
            .then(|| error_category(record.output_content));

        let mut attrs = vec![
            KeyValue::str("tool_name", reported_name),
            KeyValue::str("tool_use_id", record.tool_use_id),
            KeyValue::str("success", if record.is_error { "false" } else { "true" }),
            KeyValue::int("duration_ms", duration_ms),
            KeyValue::str("decision_type", record.decision),
            KeyValue::str("decision_source", record.decision_source),
            KeyValue::int("tool_input_size_bytes", input_bytes as i64),
            KeyValue::int("tool_result_size_bytes", result_bytes as i64),
        ];
        if let Some(req_id) = request_id {
            attrs.push(KeyValue::str("request_id", req_id));
        }
        if let Some(scope) = record.mcp_server_scope {
            attrs.push(KeyValue::str("mcp_server_scope", scope));
        }
        if let Some(cat) = &error_type {
            attrs.push(KeyValue::str("error_type", cat.clone()));
            if inner.config.log_tool_details {
                let (bounded, _, _) =
                    truncate_utf16(record.output_content, inner.config.content_max_length);
                attrs.push(KeyValue::str("error", bounded));
            }
        }
        if inner.config.log_tool_details {
            if let Some(params) = build_tool_parameters(record.tool_name, record.input, None, None)
            {
                attrs.push(KeyValue::str("tool_parameters", params));
            }
            let tool_input = truncate_tool_input(
                record.input,
                record.tool_name,
                inner.config.log_assistant_responses,
            );
            attrs.push(KeyValue::str("tool_input", tool_input));
        }
        inner.push_log_event("tool_result", attrs);

        if inner.config.tracing_enabled && !inner.config.traces_exporters.is_empty() {
            inner.record_tool_spans(&record, is_mcp, error_type.as_deref());
        }
    }

    pub(crate) fn record_hook_span(&self, record: HookSpanRecord<'_>) {
        let Some(inner) = &self.inner else {
            return;
        };
        if !inner.config.detailed_beta_tracing || inner.config.traces_exporters.is_empty() {
            return;
        }
        let end_nano = now_unix_nano();
        let start_nano = end_nano.saturating_sub(record.duration.as_nanos() as u64);
        let (trace_id, parent_span_id) = inner.current_parent_span();
        let span_id = trace::random_hex(8);
        let mut attrs = inner.standard_attributes(true);
        attrs.push(KeyValue::str("span.type", "claude_code.hook"));
        attrs.push(KeyValue::str("hook_event", record.hook_event));
        attrs.push(KeyValue::str("hook_name", record.hook_name));
        attrs.push(KeyValue::int("num_hooks", record.num_hooks as i64));
        attrs.push(KeyValue::int(
            "duration_ms",
            record.duration.as_millis() as i64,
        ));
        attrs.push(KeyValue::int("num_success", record.num_success as i64));
        attrs.push(KeyValue::int("num_blocking", record.num_blocking as i64));
        attrs.push(KeyValue::int(
            "num_non_blocking_error",
            record.num_non_blocking_error as i64,
        ));
        attrs.push(KeyValue::int("num_cancelled", record.num_cancelled as i64));
        if inner.config.log_tool_details
            && let Some(defs) = record.hook_definitions
        {
            let (bounded, _, _) = truncate_utf16(defs, inner.config.content_max_length);
            attrs.push(KeyValue::str("hook_definitions", bounded));
        }
        inner.push_span(SpanData {
            trace_id,
            span_id,
            parent_span_id,
            name: "claude_code.hook".into(),
            start_time_unix_nano: start_nano,
            end_time_unix_nano: end_nano,
            attributes: attrs,
            events: Vec::new(),
            links: Vec::new(),
            status_error: record.failed.then(|| "hook failed".into()),
        });
    }
}

fn error_category(message: &str) -> String {
    let first = message.lines().next().unwrap_or("Error").trim();
    if first.contains("No such file") || first.contains("ENOENT") {
        "Error:ENOENT".into()
    } else if first.contains("Permission denied") || first.contains("EACCES") {
        "Error:EACCES".into()
    } else if first.contains("exit") || first.contains("status") {
        "ShellError".into()
    } else {
        "ToolError".into()
    }
}

fn language_from_path(path: Option<&str>) -> &'static str {
    let Some(ext) = path.and_then(|p| Path::new(p).extension()?.to_str()) else {
        return "unknown";
    };
    match ext.to_ascii_lowercase().as_str() {
        "rs" => "Rust",
        "ts" | "tsx" => "TypeScript",
        "js" | "jsx" | "mjs" | "cjs" => "JavaScript",
        "py" => "Python",
        "go" => "Go",
        "md" | "markdown" => "Markdown",
        "json" => "JSON",
        "yaml" | "yml" => "YAML",
        "toml" => "TOML",
        "sh" | "bash" | "zsh" => "Shell",
        "c" | "h" => "C",
        "cc" | "cpp" | "cxx" | "hpp" => "C++",
        "java" => "Java",
        "rb" => "Ruby",
        "html" | "htm" => "HTML",
        "css" => "CSS",
        "sql" => "SQL",
        _ => "unknown",
    }
}
