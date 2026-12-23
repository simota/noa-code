use serde_json::{Map, Value, json};

use super::truncate::take_utf16;

pub(crate) const SCOPE_NAME: &str = "com.anthropic.claude_code";

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AttrValue {
    String(String),
    Int(i64),
    Double(f64),
    Bool(bool),
    StringArray(Vec<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct KeyValue {
    pub(crate) key: String,
    pub(crate) value: AttrValue,
}

impl KeyValue {
    pub(crate) fn str(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: AttrValue::String(value.into()),
        }
    }

    pub(crate) fn int(key: impl Into<String>, value: i64) -> Self {
        Self {
            key: key.into(),
            value: AttrValue::Int(value),
        }
    }

    pub(crate) fn double(key: impl Into<String>, value: f64) -> Self {
        Self {
            key: key.into(),
            value: AttrValue::Double(value),
        }
    }

    pub(crate) fn bool(key: impl Into<String>, value: bool) -> Self {
        Self {
            key: key.into(),
            value: AttrValue::Bool(value),
        }
    }

    pub(crate) fn strings(key: impl Into<String>, values: Vec<String>) -> Self {
        Self {
            key: key.into(),
            value: AttrValue::StringArray(values),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum MetricValue {
    Int(i64),
    Double(f64),
}

#[derive(Clone, Debug)]
pub(crate) struct MetricPoint {
    pub(crate) attributes: Vec<KeyValue>,
    pub(crate) value: MetricValue,
    pub(crate) start_time_unix_nano: u64,
    pub(crate) time_unix_nano: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct MetricSeries {
    pub(crate) name: String,
    pub(crate) unit: String,
    pub(crate) points: Vec<MetricPoint>,
}

#[derive(Clone, Debug)]
pub(crate) struct LogRecordData {
    pub(crate) time_unix_nano: u64,
    pub(crate) body: String,
    pub(crate) attributes: Vec<KeyValue>,
    pub(crate) trace_id: Option<String>,
    pub(crate) span_id: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct SpanEventData {
    pub(crate) name: String,
    pub(crate) time_unix_nano: u64,
    pub(crate) attributes: Vec<KeyValue>,
}

#[derive(Clone, Debug)]
pub(crate) struct SpanLinkData {
    pub(crate) trace_id: String,
    pub(crate) span_id: String,
}

#[derive(Clone, Debug)]
pub(crate) struct SpanData {
    pub(crate) trace_id: String,
    pub(crate) span_id: String,
    pub(crate) parent_span_id: Option<String>,
    pub(crate) name: String,
    pub(crate) start_time_unix_nano: u64,
    pub(crate) end_time_unix_nano: u64,
    pub(crate) attributes: Vec<KeyValue>,
    pub(crate) events: Vec<SpanEventData>,
    pub(crate) links: Vec<SpanLinkData>,
    pub(crate) status_error: Option<String>,
}

fn encode_attr_value(value: &AttrValue, limit: Option<usize>) -> Value {
    match value {
        AttrValue::String(text) => {
            let bounded = match limit {
                Some(max) => take_utf16(text, max),
                None => text.clone(),
            };
            json!({ "stringValue": bounded })
        }
        AttrValue::Int(number) => json!({ "intValue": number.to_string() }),
        AttrValue::Double(number) => json!({ "doubleValue": number }),
        AttrValue::Bool(flag) => json!({ "boolValue": flag }),
        AttrValue::StringArray(items) => {
            let values: Vec<Value> = items
                .iter()
                .map(|text| {
                    let bounded = match limit {
                        Some(max) => take_utf16(text, max),
                        None => text.clone(),
                    };
                    json!({ "stringValue": bounded })
                })
                .collect();
            json!({ "arrayValue": { "values": values } })
        }
    }
}

fn encode_attributes(attrs: &[KeyValue], limit: Option<usize>) -> Vec<Value> {
    attrs
        .iter()
        .map(|entry| {
            json!({
                "key": entry.key,
                "value": encode_attr_value(&entry.value, limit),
            })
        })
        .collect()
}

pub(crate) fn metrics_payload(
    resource_attrs: &[KeyValue],
    scope_version: &str,
    series: &[MetricSeries],
    cumulative: bool,
) -> Value {
    let temporality = if cumulative { 2 } else { 1 };
    let metrics: Vec<Value> = series
        .iter()
        .map(|metric| {
            let data_points: Vec<Value> = metric
                .points
                .iter()
                .map(|point| {
                    let mut dp = Map::new();
                    dp.insert(
                        "attributes".into(),
                        Value::Array(encode_attributes(&point.attributes, None)),
                    );
                    dp.insert(
                        "startTimeUnixNano".into(),
                        Value::String(point.start_time_unix_nano.to_string()),
                    );
                    dp.insert(
                        "timeUnixNano".into(),
                        Value::String(point.time_unix_nano.to_string()),
                    );
                    match point.value {
                        MetricValue::Int(v) => {
                            dp.insert("asInt".into(), Value::String(v.to_string()));
                        }
                        MetricValue::Double(v) => {
                            dp.insert("asDouble".into(), json!(v));
                        }
                    }
                    Value::Object(dp)
                })
                .collect();
            let mut m = Map::new();
            m.insert("name".into(), Value::String(metric.name.clone()));
            if !metric.unit.is_empty() {
                m.insert("unit".into(), Value::String(metric.unit.clone()));
            }
            m.insert(
                "sum".into(),
                json!({
                    "dataPoints": data_points,
                    "aggregationTemporality": temporality,
                    "isMonotonic": true,
                }),
            );
            Value::Object(m)
        })
        .collect();
    json!({
        "resourceMetrics": [{
            "resource": {
                "attributes": encode_attributes(resource_attrs, None),
            },
            "scopeMetrics": [{
                "scope": {
                    "name": SCOPE_NAME,
                    "version": scope_version,
                },
                "metrics": metrics,
            }],
        }]
    })
}

pub(crate) fn logs_payload(
    resource_attrs: &[KeyValue],
    scope_version: &str,
    records: &[LogRecordData],
    attr_limit: Option<usize>,
) -> Value {
    let log_records: Vec<Value> = records
        .iter()
        .map(|record| {
            let mut obj = Map::new();
            let ts = record.time_unix_nano.to_string();
            obj.insert("timeUnixNano".into(), Value::String(ts.clone()));
            obj.insert("observedTimeUnixNano".into(), Value::String(ts));
            obj.insert("body".into(), json!({ "stringValue": record.body }));
            obj.insert(
                "attributes".into(),
                Value::Array(encode_attributes(&record.attributes, attr_limit)),
            );
            if let Some(trace_id) = &record.trace_id {
                obj.insert("traceId".into(), Value::String(trace_id.clone()));
            }
            if let Some(span_id) = &record.span_id {
                obj.insert("spanId".into(), Value::String(span_id.clone()));
            }
            Value::Object(obj)
        })
        .collect();
    json!({
        "resourceLogs": [{
            "resource": {
                "attributes": encode_attributes(resource_attrs, None),
            },
            "scopeLogs": [{
                "scope": {
                    "name": SCOPE_NAME,
                    "version": scope_version,
                },
                "logRecords": log_records,
            }],
        }]
    })
}

pub(crate) fn traces_payload(
    resource_attrs: &[KeyValue],
    scope_version: &str,
    spans: &[SpanData],
    attr_limit: Option<usize>,
) -> Value {
    let encoded_spans: Vec<Value> = spans
        .iter()
        .map(|span| {
            let mut obj = Map::new();
            obj.insert("traceId".into(), Value::String(span.trace_id.clone()));
            obj.insert("spanId".into(), Value::String(span.span_id.clone()));
            if let Some(parent) = &span.parent_span_id {
                obj.insert("parentSpanId".into(), Value::String(parent.clone()));
            }
            obj.insert("name".into(), Value::String(span.name.clone()));
            obj.insert("kind".into(), json!(1));
            obj.insert(
                "startTimeUnixNano".into(),
                Value::String(span.start_time_unix_nano.to_string()),
            );
            obj.insert(
                "endTimeUnixNano".into(),
                Value::String(span.end_time_unix_nano.to_string()),
            );
            obj.insert(
                "attributes".into(),
                Value::Array(encode_attributes(&span.attributes, attr_limit)),
            );
            if !span.events.is_empty() {
                let events: Vec<Value> = span
                    .events
                    .iter()
                    .map(|event| {
                        json!({
                            "name": event.name,
                            "timeUnixNano": event.time_unix_nano.to_string(),
                            "attributes": encode_attributes(&event.attributes, attr_limit),
                        })
                    })
                    .collect();
                obj.insert("events".into(), Value::Array(events));
            }
            if !span.links.is_empty() {
                let links: Vec<Value> = span
                    .links
                    .iter()
                    .map(|link| {
                        json!({
                            "traceId": link.trace_id,
                            "spanId": link.span_id,
                        })
                    })
                    .collect();
                obj.insert("links".into(), Value::Array(links));
            }
            let status = match &span.status_error {
                Some(message) => json!({ "code": 2, "message": message }),
                None => json!({ "code": 0 }),
            };
            obj.insert("status".into(), status);
            Value::Object(obj)
        })
        .collect();
    json!({
        "resourceSpans": [{
            "resource": {
                "attributes": encode_attributes(resource_attrs, None),
            },
            "scopeSpans": [{
                "scope": {
                    "name": SCOPE_NAME,
                    "version": scope_version,
                },
                "spans": encoded_spans,
            }],
        }]
    })
}
