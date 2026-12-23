use std::time::{Duration, Instant};

use noa_code_core::ModelError;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_ENCODING, HeaderValue};
use serde_json::Value;

use crate::auth::RequestOverrides;
use crate::client::AnthropicClient;
use crate::{API_VERSION, CertStore, Connection, headers, network, rate_limits, timeouts};

impl AnthropicClient {
    fn request_client(&self, overrides: &RequestOverrides) -> reqwest::Client {
        let scoped = !overrides.headers.values.is_empty();
        if let Some(clients) = &overrides.tls_clients {
            return if scoped {
                clients.scoped.clone()
            } else {
                clients.plain.clone()
            };
        }
        if !scoped {
            return self.http.clone();
        }
        self.scoped_http
            .get_or_init(|| {
                self.cert_store
                    .apply(scoped_client_builder())
                    .build()
                    .expect("Anthropic HTTP client")
            })
            .clone()
    }

    pub(crate) fn request(
        &self,
        suffix: &str,
        body: &Value,
        built_in_betas: &str,
        overrides: &RequestOverrides,
    ) -> reqwest::RequestBuilder {
        let client = self.request_client(overrides);
        let hints = self
            .sends_gateway_hints()
            .then_some((network::REQUEST_CLASS_HEADER, self.request_class.name()));
        let betas = std::iter::once(built_in_betas)
            .filter(|built_in| !built_in.is_empty())
            .chain(overrides.betas.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(",");
        if let Some(gateway) = &self.cloud_gateway {
            return gateway
                .request(
                    &client,
                    suffix,
                    body.clone(),
                    &betas,
                    self.provider_model_override,
                )
                .headers(overrides.headers.values.clone())
                .headers(hint_headers(hints))
                .headers(self.encoding_headers());
        }
        let request = client
            .post(format!(
                "{}/v1/messages{suffix}",
                self.base_url.trim_end_matches('/')
            ))
            .header("anthropic-version", API_VERSION)
            .headers(hint_headers(hints))
            .headers(overrides.headers.values.clone())
            .headers(self.encoding_headers())
            .json(body);
        let request =
            if !self.api_key.is_empty() && !overrides.headers.values.contains_key("x-api-key") {
                request.header("x-api-key", &self.api_key)
            } else {
                request
            };
        if betas.is_empty() {
            request
        } else {
            request.header("anthropic-beta", betas)
        }
    }

    pub(crate) async fn post(
        &self,
        request: reqwest::RequestBuilder,
        rate_limit_generation: Option<u64>,
    ) -> Result<reqwest::Response, ModelError> {
        self.post_with_timeouts(request, rate_limit_generation, false)
            .await
            .map(|(response, _, _)| response)
    }

    pub(crate) async fn post_with_timeouts(
        &self,
        request: reqwest::RequestBuilder,
        rate_limit_generation: Option<u64>,
        streaming: bool,
    ) -> Result<(reqwest::Response, timeouts::Timeouts, tokio::time::Instant), ModelError> {
        let (client, mut request) = request.build_split();
        if let (Some(provider), Ok(request)) = (&self.aws_credentials, request.as_mut()) {
            provider.sign(request).await?;
        }
        let body_bytes = request
            .as_ref()
            .ok()
            .and_then(|request| request.body()?.as_bytes().map(<[u8]>::len))
            .unwrap_or_default();
        let timeouts = self.timeouts.resolve(self.connection(), body_bytes);
        let request = request.map(|request| self.compress_body(request));
        let sent = tokio::time::Instant::now();
        let spend_endpoint = request
            .as_ref()
            .ok()
            .filter(|_| rate_limit_generation.is_some() && self.cloud_gateway.is_none())
            .and_then(|request| {
                rate_limits::SpendEndpoint::new(&self.base_url, request.headers())
                    .filter(|endpoint| endpoint.matches_origin(request.url()))
            });
        let execute = async { client.execute(request?).await };
        let response = match timeouts.header_limit().filter(|_| streaming) {
            Some(limit) => tokio::time::timeout(limit, execute)
                .await
                .map_err(|_| self.stalled(timeouts::Stall::FirstByte(limit)))?,
            None => execute.await,
        }
        .map_err(|error| self.request_error(error))?;
        self.observe_rate_limits(&response, rate_limit_generation, spend_endpoint);
        if response.status().is_success() {
            return Ok((response, timeouts, sent));
        }
        Err(error_response(response, &timeouts).await)
    }

    fn request_error(&self, error: reqwest::Error) -> ModelError {
        let error = if self.cloud_gateway.is_some() {
            error.without_url()
        } else {
            error
        };
        if error.is_builder() {
            ModelError::Protocol(format!("cannot build request: {error}"))
        } else {
            if error.is_connect()
                && let Some(mtls) = &self.mtls
            {
                mtls.connection_failed();
            }
            ModelError::Transport(error.to_string())
        }
    }

    fn observe_rate_limits(
        &self,
        response: &reqwest::Response,
        rate_limit_generation: Option<u64>,
        spend_endpoint: Option<rate_limits::SpendEndpoint>,
    ) {
        let status = response.status();
        if let Some((tracker, generation)) = self.rate_limits.as_ref().zip(rate_limit_generation)
            && (status.is_success() || status.as_u16() == 429)
        {
            let gateway = self.cloud_gateway.is_none()
                && response
                    .url()
                    .host_str()
                    .is_some_and(|host| host.trim_end_matches('.') != "api.anthropic.com");
            let spend_endpoint =
                spend_endpoint.filter(|endpoint| endpoint.matches_origin(response.url()));
            if let Some(query) = tracker.observe(
                generation,
                response.headers(),
                status.is_success(),
                gateway,
                spend_endpoint,
                Instant::now(),
            ) {
                tracker.fetch_spend(query);
            }
        }
    }

    fn encoding_headers(&self) -> reqwest::header::HeaderMap {
        self.uncompressed_responses
            .then_some((ACCEPT_ENCODING, HeaderValue::from_static("identity")))
            .into_iter()
            .collect()
    }

    pub(crate) fn compress_body(&self, mut request: reqwest::Request) -> reqwest::Request {
        if !self.gzip_request_bodies
            || self.mtls.is_some()
            || self.connection() != Connection::Direct
            || request.headers().contains_key(CONTENT_ENCODING)
        {
            return request;
        }
        let Some(body) = request
            .body()
            .and_then(reqwest::Body::as_bytes)
            .filter(|body| body.len() >= network::GZIP_MINIMUM_BODY_BYTES)
        else {
            return request;
        };
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut encoder, body).expect("gzip into memory");
        let compressed = encoder.finish().expect("gzip into memory");
        *request.body_mut() = Some(compressed.into());
        request
            .headers_mut()
            .insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        request
    }
}

async fn error_response(response: reqwest::Response, timeouts: &timeouts::Timeouts) -> ModelError {
    let status = response.status();
    let retry_after = retry_after(&response);
    let error_body_limit = timeouts.error_body_limit();
    let body = match tokio::time::timeout(error_body_limit, response.text()).await {
        Ok(body) => body.unwrap_or_default(),
        Err(_) => format!(
            "[no complete error body within {}s]",
            error_body_limit.as_secs_f64()
        ),
    };
    if let Some(detail) = context_overflow(status.as_u16(), &body) {
        return ModelError::ContextOverflow(detail);
    }
    ModelError::Http {
        status: status.as_u16(),
        body,
        retry_after,
    }
}

pub(crate) fn context_overflow(status: u16, body: &str) -> Option<String> {
    let error = serde_json::from_str::<Value>(body).ok();
    let message = error
        .as_ref()
        .and_then(|error| error["error"]["message"].as_str())
        .unwrap_or(body);
    let lower = message.to_ascii_lowercase();
    let overflow = status == 413
        || status == 400
            && (lower.contains("prompt is too long") || lower.contains("exceed context limit"));
    overflow.then(|| format!("HTTP {status}: {message}"))
}

pub(crate) fn plain_client(store: CertStore) -> reqwest::Client {
    store
        .apply(reqwest::Client::builder())
        .build()
        .expect("Anthropic HTTP client")
}

pub(crate) fn scoped_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::custom(|attempt| {
        if attempt
            .previous()
            .last()
            .is_some_and(|from| !headers::same_origin(from, attempt.url()))
        {
            attempt.stop()
        } else {
            reqwest::redirect::Policy::default().redirect(attempt)
        }
    }))
}

fn hint_headers(hints: Option<(&'static str, &'static str)>) -> reqwest::header::HeaderMap {
    hints
        .into_iter()
        .map(|(name, value)| {
            (
                reqwest::header::HeaderName::from_static(name),
                HeaderValue::from_static(value),
            )
        })
        .collect()
}

pub(crate) fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    response
        .headers()
        .get("retry-after")?
        .to_str()
        .ok()?
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
}
