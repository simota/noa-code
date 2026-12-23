use super::trace;
use serde_json::Value;
use std::time::Duration;

use super::TelemetryInner;
use super::clock::now_unix_nano;
use super::otlp::{KeyValue, SpanData, SpanEventData};
use super::records::ToolTelemetryRecord;
use super::truncate::truncate_utf16;

impl TelemetryInner {
    pub(super) fn record_tool_spans(
        &self,
        record: &ToolTelemetryRecord<'_>,
        is_mcp: bool,
        error_cat: Option<&str>,
    ) {
        let end_nano = now_unix_nano();
        let total_dur = record.duration.saturating_add(record.wait_duration);
        let start_nano = end_nano.saturating_sub(total_dur.as_nanos() as u64);
        let wait_end_nano = start_nano.saturating_add(record.wait_duration.as_nanos() as u64);
        let (trace_id, parent_span_id, tool_span_id) = {
            let active = self.active_trace.read().expect("active trace");
            let (tid, pid) = if let Some(interaction) = &active.interaction {
                (
                    interaction.context.trace_id.clone(),
                    Some(interaction.context.span_id.clone()),
                )
            } else if let Some(inbound) = &self.config.inbound_trace {
                (inbound.trace_id.clone(), Some(inbound.span_id.clone()))
            } else {
                (trace::random_hex(16), None)
            };
            let sid = active
                .tool_span
                .as_ref()
                .map(|t| t.span_id.clone())
                .unwrap_or_else(|| trace::random_hex(8));
            (tid, pid, sid)
        };

        let tool_attrs = self.tool_span_attributes(record, is_mcp, total_dur);

        let mut events = Vec::new();
        if self.config.log_tool_content
            && !record.is_error
            && let Some(event) = build_tool_output_event(
                record,
                is_mcp,
                self.config.log_tool_details,
                self.config.content_max_length,
                end_nano,
            )
        {
            events.push(event);
        }

        self.push_blocked_span(
            record,
            (&trace_id, &tool_span_id),
            (start_nano, wait_end_nano),
        );
        self.push_execution_span(
            record,
            error_cat,
            (&trace_id, &tool_span_id),
            (wait_end_nano, end_nano),
        );

        self.push_span(SpanData {
            trace_id,
            span_id: tool_span_id,
            parent_span_id,
            name: "claude_code.tool".into(),
            start_time_unix_nano: start_nano,
            end_time_unix_nano: end_nano,
            attributes: tool_attrs,
            events,
            links: Vec::new(),
            status_error: None,
        });
    }

    fn tool_span_attributes(
        &self,
        record: &ToolTelemetryRecord<'_>,
        is_mcp: bool,
        total_dur: Duration,
    ) -> Vec<KeyValue> {
        let mut tool_attrs = self.standard_attributes(true);
        tool_attrs.push(KeyValue::str("span.type", "claude_code.tool"));
        tool_attrs.push(KeyValue::str("tool_name", record.tool_name));
        tool_attrs.push(KeyValue::str(
            "tool_name_safe",
            if is_mcp {
                "mcp_other"
            } else {
                record.tool_name
            },
        ));
        tool_attrs.push(KeyValue::int("duration_ms", total_dur.as_millis() as i64));
        tool_attrs.push(KeyValue::int(
            "result_tokens",
            (record.output_content.len() / 4) as i64,
        ));
        tool_attrs.push(KeyValue::str("tool_use_id", record.tool_use_id));
        tool_attrs.push(KeyValue::str("gen_ai.tool.call.id", record.tool_use_id));
        if self.config.log_tool_details {
            if let Some(path) = record.file_path {
                tool_attrs.push(KeyValue::str("file_path", path));
            }
            if matches!(record.tool_name, "bash" | "Bash")
                && let Some(cmd) = record.input.get("command").and_then(Value::as_str)
            {
                tool_attrs.push(KeyValue::str("full_command", cmd));
            }
            if record.tool_name == "Skill"
                && let Some(skill) = record.input.get("skill").and_then(Value::as_str)
            {
                tool_attrs.push(KeyValue::str("skill_name", skill));
            }
            if matches!(record.tool_name, "Agent" | "Task")
                && let Some(sub) = record.input.get("subagent_type").and_then(Value::as_str)
            {
                tool_attrs.push(KeyValue::str("subagent_type", sub));
            }
        }
        if self.config.detailed_beta_tracing {
            if self.config.log_tool_content {
                let (bounded, _, _) =
                    truncate_utf16(record.output_content, self.config.content_max_length);
                tool_attrs.push(KeyValue::str("new_context", bounded));
            }
            if self.config.log_tool_details {
                let serialized = serde_json::to_string(record.input).unwrap_or_default();
                let (bounded, _, _) = truncate_utf16(&serialized, self.config.content_max_length);
                tool_attrs.push(KeyValue::str("tool_input", bounded));
            }
        }

        tool_attrs
    }

    fn push_blocked_span(
        &self,
        record: &ToolTelemetryRecord<'_>,
        (trace_id, tool_span_id): (&str, &str),
        (start_nano, end_nano): (u64, u64),
    ) {
        let blocked_span_id = trace::random_hex(8);
        let mut blocked_attrs = self.standard_attributes(true);
        blocked_attrs.push(KeyValue::str(
            "span.type",
            "claude_code.tool.blocked_on_user",
        ));
        blocked_attrs.push(KeyValue::int(
            "duration_ms",
            record.wait_duration.as_millis() as i64,
        ));
        blocked_attrs.push(KeyValue::str("decision", record.decision));
        blocked_attrs.push(KeyValue::str("source", record.decision_source));
        self.push_span(SpanData {
            trace_id: trace_id.to_owned(),
            span_id: blocked_span_id,
            parent_span_id: Some(tool_span_id.to_owned()),
            name: "claude_code.tool.blocked_on_user".into(),
            start_time_unix_nano: start_nano,
            end_time_unix_nano: end_nano,
            attributes: blocked_attrs,
            events: Vec::new(),
            links: Vec::new(),
            status_error: None,
        });
    }

    fn push_execution_span(
        &self,
        record: &ToolTelemetryRecord<'_>,
        error_cat: Option<&str>,
        (trace_id, tool_span_id): (&str, &str),
        (start_nano, end_nano): (u64, u64),
    ) {
        let exec_span_id = trace::random_hex(8);
        let mut exec_attrs = self.standard_attributes(true);
        exec_attrs.push(KeyValue::str("span.type", "claude_code.tool.execution"));
        exec_attrs.push(KeyValue::int(
            "duration_ms",
            record.duration.as_millis() as i64,
        ));
        exec_attrs.push(KeyValue::str("tool_use_id", record.tool_use_id));
        exec_attrs.push(KeyValue::str("gen_ai.tool.call.id", record.tool_use_id));
        exec_attrs.push(KeyValue::bool("success", !record.is_error));
        let exec_status_error = if let Some(cat) = error_cat {
            let err_val = if self.config.log_tool_details {
                truncate_utf16(record.output_content, self.config.content_max_length).0
            } else {
                cat.to_owned()
            };
            exec_attrs.push(KeyValue::str("error", err_val.clone()));
            exec_attrs.push(KeyValue::str("error_class", sanitize_identifier(cat)));
            Some(err_val)
        } else {
            None
        };
        self.push_span(SpanData {
            trace_id: trace_id.to_owned(),
            span_id: exec_span_id,
            parent_span_id: Some(tool_span_id.to_owned()),
            name: "claude_code.tool.execution".into(),
            start_time_unix_nano: start_nano,
            end_time_unix_nano: end_nano,
            attributes: exec_attrs,
            events: Vec::new(),
            links: Vec::new(),
            status_error: exec_status_error,
        });
    }
}

fn build_tool_output_event(
    record: &ToolTelemetryRecord<'_>,
    is_mcp: bool,
    log_details: bool,
    max_len: usize,
    time_unix_nano: u64,
) -> Option<SpanEventData> {
    let mut attrs = Vec::new();
    let mut push_truncated = |key: &str, value: &str| {
        let (bounded, truncated, original) = truncate_utf16(value, max_len);
        attrs.push(KeyValue::str(key, bounded));
        if truncated {
            attrs.push(KeyValue::bool(format!("{key}_truncated"), true));
            attrs.push(KeyValue::int(
                format!("{key}_original_length"),
                original as i64,
            ));
        }
    };
    match record.tool_name {
        "read" | "Read" => {
            if !record.is_file_text_read {
                return None;
            }
            push_truncated("content", record.output_content);
            if log_details && let Some(path) = record.file_path {
                push_truncated("file_path", path);
            }
        }
        "bash" | "Bash" => {
            push_truncated("output", record.output_content);
            if log_details && let Some(cmd) = record.input.get("command").and_then(Value::as_str) {
                push_truncated("bash_command", cmd);
            }
        }
        "edit" | "Edit" => {
            if !log_details {
                return None;
            }
            let diff = record.diff_text.unwrap_or(record.output_content);
            push_truncated("diff", diff);
            if let Some(path) = record.file_path {
                push_truncated("file_path", path);
            }
        }
        "write" | "Write" => {
            if !log_details {
                return None;
            }
            let content = record
                .input
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or(record.output_content);
            push_truncated("content", content);
            if let Some(path) = record.file_path {
                push_truncated("file_path", path);
            }
        }
        "WebFetch" | "WebSearch" => {
            push_truncated("output", record.output_content);
        }
        _ if is_mcp => {
            push_truncated("output", record.output_content);
        }
        _ => return None,
    }
    Some(SpanEventData {
        name: "tool.output".into(),
        time_unix_nano,
        attributes: attrs,
    })
}

fn sanitize_identifier(input: &str) -> String {
    input
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}
