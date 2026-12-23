use super::trace;
use std::sync::atomic::Ordering;

use super::TelemetryInner;
use super::clock::{iso8601_now, now_unix_nano};
use super::otlp::{KeyValue, LogRecordData, MetricPoint, MetricSeries, MetricValue, SpanData};

impl TelemetryInner {
    pub(super) fn current_parent_span(&self) -> (String, Option<String>) {
        let active = self.active_trace.read().expect("active trace");
        if let Some(interaction) = &active.interaction {
            return (
                interaction.context.trace_id.clone(),
                Some(interaction.context.span_id.clone()),
            );
        }
        if let Some(inbound) = &self.config.inbound_trace {
            return (inbound.trace_id.clone(), Some(inbound.span_id.clone()));
        }
        (trace::random_hex(16), None)
    }

    pub(super) fn push_int_metric(
        &self,
        name: &str,
        unit: &str,
        value: i64,
        attributes: Vec<KeyValue>,
    ) {
        if self.config.metrics_exporters.is_empty() {
            return;
        }
        let point = MetricPoint {
            attributes,
            value: MetricValue::Int(value),
            start_time_unix_nano: self.start_time_unix_nano,
            time_unix_nano: now_unix_nano(),
        };
        self.push_metric_point(name, unit, point);
    }

    pub(super) fn push_double_metric(
        &self,
        name: &str,
        unit: &str,
        value: f64,
        attributes: Vec<KeyValue>,
    ) {
        if self.config.metrics_exporters.is_empty() {
            return;
        }
        let point = MetricPoint {
            attributes,
            value: MetricValue::Double(value),
            start_time_unix_nano: self.start_time_unix_nano,
            time_unix_nano: now_unix_nano(),
        };
        self.push_metric_point(name, unit, point);
    }

    fn push_metric_point(&self, name: &str, unit: &str, point: MetricPoint) {
        let mut state = self.state.lock().expect("telemetry state");
        if let Some(series) = state.metrics.iter_mut().find(|m| m.name == name) {
            series.points.push(point);
        } else {
            state.metrics.push(MetricSeries {
                name: name.to_owned(),
                unit: unit.to_owned(),
                points: vec![point],
            });
        }
    }

    pub(super) fn record_active_time_inner(&self, kind: &str, seconds: f64) {
        if seconds <= 0.0 || self.config.metrics_exporters.is_empty() {
            return;
        }
        let mut attrs = self.standard_attributes(false);
        attrs.push(KeyValue::str("type", kind));
        self.push_double_metric("claude_code.active_time.total", "s", seconds, attrs);
    }

    pub(super) fn push_log_event(&self, event_name: &str, mut extra_attrs: Vec<KeyValue>) {
        if self.config.logs_exporters.is_empty() {
            return;
        }
        let seq = self.event_sequence.fetch_add(1, Ordering::Relaxed);
        let (trace_id, span_id) = {
            let active = self.active_trace.read().expect("active trace");
            if let Some(interaction) = &active.interaction {
                (
                    Some(interaction.context.trace_id.clone()),
                    Some(interaction.context.span_id.clone()),
                )
            } else if let Some(inbound) = &self.config.inbound_trace {
                (
                    Some(inbound.trace_id.clone()),
                    Some(inbound.span_id.clone()),
                )
            } else {
                (None, None)
            }
        };
        let mut attrs = self.standard_attributes(true);
        attrs.push(KeyValue::str("event.name", event_name));
        attrs.push(KeyValue::str("event.timestamp", iso8601_now()));
        attrs.push(KeyValue::int("event.sequence", seq as i64));
        attrs.append(&mut extra_attrs);
        let record = LogRecordData {
            time_unix_nano: now_unix_nano(),
            body: format!("claude_code.{event_name}"),
            attributes: attrs,
            trace_id,
            span_id,
        };
        self.state
            .lock()
            .expect("telemetry state")
            .logs
            .push(record);
    }

    pub(super) fn push_span(&self, span: SpanData) {
        self.state.lock().expect("telemetry state").spans.push(span);
    }

    pub(super) fn report_diag(&self, message: &str) {
        if self.config.diag_stderr {
            eprintln!("[3P telemetry] {message}");
        }
    }
}
