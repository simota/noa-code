use serde_json::{Map, Value};

use super::Telemetry;
use super::otlp::KeyValue;
use super::redact::redact_managed_settings;

impl Telemetry {
    pub(crate) fn record_session_start(&self, start_type: &str) {
        let Some(inner) = &self.inner else {
            return;
        };
        let mut attrs = inner.standard_attributes(false);
        attrs.push(KeyValue::str("start_type", start_type));
        inner.push_int_metric("claude_code.session.count", "", 1, attrs);
    }

    pub(crate) fn record_managed_settings_resolved(
        &self,
        trigger: &str,
        sources: &[&str],
        source_behavior: &str,
        resolved: Option<&Map<String, Value>>,
    ) {
        let Some(inner) = &self.inner else {
            return;
        };
        if inner.config.logs_exporters.is_empty() {
            return;
        }
        let mut attrs = vec![
            KeyValue::str("managed_settings.trigger", trigger),
            KeyValue::strings(
                "managed_settings.sources",
                sources.iter().map(|s| (*s).to_owned()).collect(),
            ),
            KeyValue::str("managed_settings.source_behavior", source_behavior),
            KeyValue::str("managed_settings.helper.state", "none"),
            KeyValue::str("managed_settings.helper.applied", "none"),
        ];
        if inner.config.log_managed_settings
            && trigger != "refused"
            && let Some(resolved_map) = resolved
            && !resolved_map.is_empty()
        {
            let (settings_json, truncated, sha256) = redact_managed_settings(resolved_map);
            attrs.push(KeyValue::str("managed_settings.resolved_sha256", sha256));
            attrs.push(KeyValue::str("managed_settings.settings", settings_json));
            attrs.push(KeyValue::bool(
                "managed_settings.settings_truncated",
                truncated,
            ));
        }
        inner.push_log_event("managed_settings_resolved", attrs);
    }

    pub(crate) fn record_lines_of_code(&self, added: u64, removed: u64, model: Option<&str>) {
        let Some(inner) = &self.inner else {
            return;
        };
        if added > 0 {
            let mut attrs = inner.standard_attributes(false);
            attrs.push(KeyValue::str("type", "added"));
            if let Some(model) = model {
                attrs.push(KeyValue::str("model", model));
            }
            inner.push_int_metric("claude_code.lines_of_code.count", "", added as i64, attrs);
        }
        if removed > 0 {
            let mut attrs = inner.standard_attributes(false);
            attrs.push(KeyValue::str("type", "removed"));
            if let Some(model) = model {
                attrs.push(KeyValue::str("model", model));
            }
            inner.push_int_metric("claude_code.lines_of_code.count", "", removed as i64, attrs);
        }
    }

    pub(crate) fn record_commit(&self) {
        let Some(inner) = &self.inner else {
            return;
        };
        let attrs = inner.standard_attributes(false);
        inner.push_int_metric("claude_code.commit.count", "", 1, attrs);
    }

    pub(crate) fn record_pull_request(&self) {
        let Some(inner) = &self.inner else {
            return;
        };
        let attrs = inner.standard_attributes(false);
        inner.push_int_metric("claude_code.pull_request.count", "", 1, attrs);
    }
}
