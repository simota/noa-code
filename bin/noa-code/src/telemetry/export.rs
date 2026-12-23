use super::headers_helper::OtelHeadersHelper;
use std::time::Duration;

use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;

use super::config::ExporterKind;
use super::otlp::{logs_payload, metrics_payload, traces_payload};
use super::{SCOPE_VERSION, Telemetry, TelemetryInner};

impl Telemetry {
    pub(crate) async fn flush(&self) {
        let Some(inner) = &self.inner else {
            return;
        };
        let timeout = Duration::from_millis(inner.config.flush_timeout_ms);
        if tokio::time::timeout(timeout, inner.export_pending())
            .await
            .is_err()
        {
            inner.report_diag(&format!(
                "flush timed out after {}ms",
                inner.config.flush_timeout_ms
            ));
        }
    }

    pub(crate) async fn shutdown(&self) {
        let Some(inner) = &self.inner else {
            return;
        };
        let timeout = Duration::from_millis(inner.config.shutdown_timeout_ms);
        if tokio::time::timeout(timeout, inner.export_pending())
            .await
            .is_err()
        {
            inner.report_diag(&format!(
                "shutdown timed out after {}ms",
                inner.config.shutdown_timeout_ms
            ));
        }
    }
}

impl TelemetryInner {
    async fn export_pending(&self) {
        let (metrics, logs, spans) = {
            let mut state = self.state.lock().expect("telemetry state");
            (
                std::mem::take(&mut state.metrics),
                std::mem::take(&mut state.logs),
                std::mem::take(&mut state.spans),
            )
        };
        let needs_otlp = (!metrics.is_empty()
            && self.config.metrics_exporters.contains(&ExporterKind::Otlp))
            || (!logs.is_empty() && self.config.logs_exporters.contains(&ExporterKind::Otlp))
            || (!spans.is_empty() && self.config.traces_exporters.contains(&ExporterKind::Otlp));

        let helper_headers = match self.headers_helper.as_ref().filter(|_| needs_otlp) {
            Some(helper) => match self.helper_headers(helper).await {
                Some(headers) => Some(headers),
                None => return,
            },
            None => None,
        };
        let helper_headers = helper_headers.as_deref();

        if !metrics.is_empty() {
            let payload = metrics_payload(
                &self.resource_attrs,
                SCOPE_VERSION,
                &metrics,
                self.config.temporality_cumulative,
            );
            self.emit_payload(
                &self.config.metrics_exporters,
                &self.config.metrics_endpoint,
                &self.config.metrics_headers,
                helper_headers,
                &payload,
            )
            .await;
        }
        if !logs.is_empty() {
            let payload = logs_payload(
                &self.resource_attrs,
                SCOPE_VERSION,
                &logs,
                self.config.log_attr_length_limit,
            );
            self.emit_payload(
                &self.config.logs_exporters,
                &self.config.logs_endpoint,
                &self.config.logs_headers,
                helper_headers,
                &payload,
            )
            .await;
        }
        if !spans.is_empty() {
            let payload = traces_payload(
                &self.resource_attrs,
                SCOPE_VERSION,
                &spans,
                self.config.span_attr_length_limit,
            );
            self.emit_payload(
                &self.config.traces_exporters,
                &self.config.traces_endpoint,
                &self.config.traces_headers,
                helper_headers,
                &payload,
            )
            .await;
        }
    }

    async fn helper_headers(&self, helper: &OtelHeadersHelper) -> Option<Vec<(String, String)>> {
        match helper.headers().await {
            Ok(headers) => Some(headers),
            Err(error) => {
                if !self.config.interactive
                    || self.config.diag_stderr
                    || helper.take_first_failure_warning()
                {
                    eprintln!(
                        "[3P telemetry] otelHeadersHelper failed; telemetry is not being exported: {error}"
                    );
                }
                None
            }
        }
    }

    async fn emit_payload(
        &self,
        exporters: &[ExporterKind],
        endpoint: &str,
        static_headers: &[(String, String)],
        dynamic_headers: Option<&[(String, String)]>,
        payload: &Value,
    ) {
        for exporter in exporters {
            match exporter {
                ExporterKind::Otlp => {
                    self.post_otlp(endpoint, static_headers, dynamic_headers, payload)
                        .await;
                }
                ExporterKind::Console => {
                    eprintln!("{payload}");
                }
            }
        }
    }

    async fn post_otlp(
        &self,
        endpoint: &str,
        static_headers: &[(String, String)],
        dynamic_headers: Option<&[(String, String)]>,
        payload: &Value,
    ) {
        let body = match serde_json::to_vec(payload) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.report_diag(&format!("failed to serialize OTLP payload: {error}"));
                return;
            }
        };
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Ok(len) = HeaderValue::from_str(&body.len().to_string()) {
            headers.insert(CONTENT_LENGTH, len);
        }
        for (name, value) in static_headers
            .iter()
            .chain(dynamic_headers.into_iter().flatten())
        {
            if let (Ok(hname), Ok(hval)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                headers.insert(hname, hval);
            }
        }
        let client = if is_loopback_endpoint(endpoint) {
            &self.loopback_client
        } else {
            &self.client
        };
        match client
            .post(endpoint)
            .headers(headers)
            .body(body)
            .send()
            .await
        {
            Ok(response) => {
                if !response.status().is_success() {
                    self.report_diag(&format!(
                        "OTLP export to {endpoint} failed with HTTP {}",
                        response.status()
                    ));
                }
            }
            Err(error) => {
                self.report_diag(&format!("OTLP export to {endpoint} failed: {error}"));
            }
        }
    }
}

fn is_loopback_endpoint(endpoint: &str) -> bool {
    reqwest::Url::parse(endpoint).ok().is_some_and(|url| {
        url.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
    })
}
