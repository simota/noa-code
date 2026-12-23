use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::clock::iso8601_now;
use super::config::RawApiBodiesMode;
use super::observer::AnthropicTelemetry;
use super::otlp::KeyValue;
use super::redact::redact_thinking_in_json;
use super::truncate::truncate_utf16;

impl AnthropicTelemetry {
    fn push_inline_body(&self, attrs: &mut Vec<KeyValue>, serialized: &str) {
        let (bounded, truncated, original_len) =
            truncate_utf16(serialized, self.inner.config.content_max_length);
        attrs.push(KeyValue::str("body", bounded));
        attrs.push(KeyValue::int("body_length", original_len as i64));
        if truncated {
            attrs.push(KeyValue::str("body_truncated", "true"));
        }
    }

    pub(super) fn emit_raw_request_body(
        &self,
        request_body_id: &str,
        model: &str,
        body: &Value,
    ) -> Option<String> {
        let mode = &self.inner.config.log_raw_api_bodies;
        if *mode == RawApiBodiesMode::Off {
            return None;
        }
        let redacted = redact_thinking_in_json(body);
        let serialized = serde_json::to_string(&redacted).unwrap_or_default();
        let mut attrs = vec![
            KeyValue::str("model", model),
            KeyValue::str("query_source", self.query_source.clone()),
            KeyValue::str("request_body_id", request_body_id),
        ];
        let mut written_file = None;
        match mode {
            RawApiBodiesMode::Off => return None,
            RawApiBodiesMode::Inline => {
                self.push_inline_body(&mut attrs, &serialized);
            }
            RawApiBodiesMode::File(dir) => {
                if fs::create_dir_all(dir).is_ok() {
                    let filename = format!("{request_body_id}.request.json");
                    let path = dir.join(&filename);
                    let abs = abs_path(&path);
                    if fs::write(&abs, serialized.as_bytes()).is_ok() {
                        let ref_str = abs.to_string_lossy().into_owned();
                        attrs.push(KeyValue::str("body_ref", ref_str));
                        attrs.push(KeyValue::int("body_length", serialized.len() as i64));
                        written_file = Some(filename);
                    }
                }
            }
        }
        self.inner.push_log_event("api_request_body", attrs);
        written_file
    }

    pub(super) fn emit_raw_response_body(
        &self,
        request_body_id: &str,
        model: &str,
        request_id: Option<&str>,
        message_id: Option<&str>,
        request_file: Option<&str>,
        raw_response: &Value,
    ) {
        let mode = &self.inner.config.log_raw_api_bodies;
        if *mode == RawApiBodiesMode::Off {
            return;
        }
        let redacted = redact_thinking_in_json(raw_response);
        let serialized = serde_json::to_string(&redacted).unwrap_or_default();
        let mut attrs = vec![
            KeyValue::str("model", model),
            KeyValue::str("query_source", self.query_source.clone()),
            KeyValue::str("request_body_id", request_body_id),
        ];
        if let Some(req_id) = request_id {
            attrs.push(KeyValue::str("request_id", req_id));
        }
        if let Some(msg_id) = message_id {
            attrs.push(KeyValue::str("message.id", msg_id));
        }
        match mode {
            RawApiBodiesMode::Off => return,
            RawApiBodiesMode::Inline => {
                self.push_inline_body(&mut attrs, &serialized);
            }
            RawApiBodiesMode::File(dir) => {
                if fs::create_dir_all(dir).is_ok() {
                    let stem = request_id
                        .map(sanitize_filename_stem)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| request_body_id.to_owned());
                    let filename = format!("{stem}.response.json");
                    let path = dir.join(&filename);
                    let abs = abs_path(&path);
                    if fs::write(&abs, serialized.as_bytes()).is_ok() {
                        attrs.push(KeyValue::str(
                            "body_ref",
                            abs.to_string_lossy().into_owned(),
                        ));
                        attrs.push(KeyValue::int("body_length", serialized.len() as i64));
                        let index_path = dir.join("index.jsonl");
                        if let Ok(mut file) = OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(&index_path)
                        {
                            let session_id =
                                self.inner.session_id.read().expect("session id").clone();
                            let entry = json!({
                                "timestamp": iso8601_now(),
                                "session_id": session_id,
                                "query_source": self.query_source,
                                "model": model,
                                "request_id": request_id,
                                "message_id": message_id,
                                "message_uuid": Value::Null,
                                "request_file": request_file,
                                "response_file": filename,
                            });
                            let _ = writeln!(file, "{entry}");
                        }
                    }
                }
            }
        }
        self.inner.push_log_event("api_response_body", attrs);
    }
}

fn sanitize_filename_stem(input: &str) -> String {
    input
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        .collect()
}

fn abs_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_owned())
    }
}
