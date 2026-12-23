use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use noa_code_core::ModelError;
use reqwest::header::{AUTHORIZATION, Entry, HeaderValue};
use serde_json::{Map, Value};

use crate::client::AnthropicClient;
use crate::transport::scoped_client_builder;
use crate::{CloudGateway, CloudGatewayProtocol, CustomHeaders, mtls};

pub(crate) const BEDROCK_SERVICE_TIER_HEADER: &str = "x-amzn-bedrock-service-tier";

pub type ApiKeyFuture<'a> = Pin<Box<dyn Future<Output = Result<Arc<str>, ModelError>> + Send + 'a>>;

pub trait ApiKeySource: Send + Sync {
    fn key(&self, rejected: Option<Arc<str>>) -> ApiKeyFuture<'_>;

    fn sends_api_key(&self) -> bool {
        true
    }

    fn refresh_on_forbidden(&self) -> bool {
        true
    }
}

pub type HeaderFuture<'a> = Pin<Box<dyn Future<Output = Vec<(String, String)>> + Send + 'a>>;

pub trait HeaderSource: Send + Sync {
    fn headers(&self, rejected: bool) -> HeaderFuture<'_>;
}

#[derive(Default)]
pub(crate) struct RequestOverrides {
    pub(crate) generation: bool,
    pub(crate) body: Map<String, Value>,
    pub(crate) betas: Vec<String>,
    pub(crate) headers: CustomHeaders,
    pub(crate) helper_key: Option<Arc<str>>,
    generated_headers: Vec<(String, String)>,
    pub(crate) tls_clients: Option<mtls::Clients>,
}

impl AnthropicClient {
    pub(crate) fn request_headers(
        &self,
        generation: bool,
        helper_key: Option<&str>,
    ) -> Result<CustomHeaders, ModelError> {
        let mantle = self.uses_mantle_gateway();
        let bearer = if mantle { "" } else { &self.auth_token };
        let mut headers = CustomHeaders::parse(&self.custom_headers, bearer)?;
        if let Some(CloudGatewayProtocol::ClaudeAws { workspace, .. }) =
            self.cloud_gateway.as_ref().map(CloudGateway::protocol)
        {
            headers.values.insert(
                "anthropic-workspace-id",
                HeaderValue::from_str(workspace).expect("validated AWS workspace"),
            );
            if !self.api_key.is_empty() {
                headers.add_cloud_api_key(&self.api_key, "Claude Platform on AWS")?;
            }
        }
        if let Some(CloudGatewayProtocol::ClaudeGoogleCloud { custom_base, .. }) =
            self.cloud_gateway.as_ref().map(CloudGateway::protocol)
        {
            headers.values.remove("anthropic-workspace-id");
            if !custom_base {
                headers.values.remove("x-api-key");
            }
        }
        if self.uses_foundry_gateway() && !self.api_key.is_empty() {
            headers.add_cloud_api_key(&self.api_key, "Microsoft Foundry")?;
        }
        if mantle && !self.auth_token.is_empty() {
            headers.add_cloud_api_key(&self.auth_token, "Amazon Bedrock")?;
        }
        if generation
            && self.uses_bedrock_invoke()
            && let Some(tier) = self
                .cloud_gateway
                .as_ref()
                .and_then(CloudGateway::bedrock_service_tier)
            && let Entry::Vacant(entry) = headers.values.entry(BEDROCK_SERVICE_TIER_HEADER)
        {
            let value = HeaderValue::from_str(tier)
                .ok()
                .filter(|value| value.to_str().is_ok())
                .ok_or_else(|| {
                    ModelError::Protocol(
                        "Invalid ANTHROPIC_BEDROCK_SERVICE_TIER header value".into(),
                    )
                })?;
            entry.insert(value);
        }
        if let Some(key) = helper_key {
            headers.add_helper_key(key, self.helper_sends_api_key())?;
        }
        Ok(headers)
    }

    pub(crate) async fn request_overrides(
        &self,
        generation: bool,
    ) -> Result<RequestOverrides, ModelError> {
        let generated_headers = match &self.header_source {
            Some(source) => source.headers(false).await,
            None => Vec::new(),
        };
        let mut headers = self.request_headers(generation, None)?;
        headers.add_generated(&generated_headers)?;
        let explicit_google_auth = matches!(
            self.cloud_gateway.as_ref().map(CloudGateway::protocol),
            Some(CloudGatewayProtocol::ClaudeGoogleCloud { .. })
        ) && headers
            .values
            .get(AUTHORIZATION)
            .is_some_and(|value| !value.is_empty());
        let helper_key = if let Some(source) = &self.api_key_source
            && !explicit_google_auth
        {
            let key = source
                .key(None)
                .await
                .map_err(|error| self.helper_error(error))?;
            headers.add_helper_key(&key, self.helper_sends_api_key())?;
            Some(key)
        } else {
            None
        };
        if self.cloud_gateway.is_none() && self.api_key.is_empty() && !headers.authenticates() {
            return Err(ModelError::Protocol(
                "No Anthropic request credentials are configured".into(),
            ));
        }
        let body = if generation {
            self.extra_body()
        } else {
            Map::new()
        };
        let tls_clients = self
            .mtls
            .as_ref()
            .map(|mtls| {
                mtls.clients(
                    || self.cert_store.apply(reqwest::Client::builder()),
                    || self.cert_store.apply(scoped_client_builder()),
                )
            })
            .transpose()?;
        Ok(RequestOverrides {
            generated_headers,
            tls_clients,
            generation,
            body,
            betas: self.extra_betas(),
            headers,
            helper_key,
        })
    }

    pub(crate) async fn post_authenticated<T, F>(
        &self,
        overrides: &mut RequestOverrides,
        mut request: impl FnMut(&RequestOverrides) -> reqwest::RequestBuilder,
        mut send: impl FnMut(reqwest::RequestBuilder) -> F,
    ) -> Result<T, ModelError>
    where
        F: Future<Output = Result<T, ModelError>>,
    {
        let result = send(request(overrides)).await;
        if let (Some(source), Some(rejected)) = (&self.api_key_source, &overrides.helper_key)
            && matches!(
                &result,
                Err(ModelError::Http {
                    status,
                    ..
                }) if *status == 401 || *status == 403
                    && source.refresh_on_forbidden() && self.google_adc_provider().is_none()
            )
            && self.auth_token.is_empty()
        {
            let rejected = rejected.clone();
            let key = source
                .key(Some(rejected.clone()))
                .await
                .map_err(|error| self.helper_error(error.redact(&rejected)))?;
            overrides.headers = self.request_headers(overrides.generation, Some(&key))?;
            overrides
                .headers
                .add_generated(&overrides.generated_headers)?;
            overrides.helper_key = Some(key);
            return send(request(overrides))
                .await
                .map_err(|error| error.redact(&rejected));
        }
        if let Some(provider) = &self.aws_credentials
            && matches!(
                &result,
                Err(ModelError::Http {
                    status: 401 | 403,
                    ..
                })
            )
        {
            provider.reject().await?;
            return send(request(overrides)).await;
        }
        if let Some(source) = &self.header_source
            && matches!(
                &result,
                Err(ModelError::Http {
                    status: 401 | 403,
                    ..
                })
            )
        {
            let refreshed = source.headers(true).await;
            if refreshed != overrides.generated_headers {
                overrides.headers =
                    self.request_headers(overrides.generation, overrides.helper_key.as_deref())?;
                overrides.headers.add_generated(&refreshed)?;
                overrides.generated_headers = refreshed;
                return send(request(overrides)).await;
            }
        }
        result
    }

    fn helper_error(&self, error: ModelError) -> ModelError {
        if let Some(provider) = self.google_adc_provider() {
            ModelError::Protocol(format!(
                "{provider} ADC via gcloud auth application-default print-access-token: {error}"
            ))
        } else if self.uses_foundry_gateway() {
            ModelError::Protocol(format!("Microsoft Foundry Entra ID: {error}"))
        } else {
            error
        }
    }

    fn helper_sends_api_key(&self) -> bool {
        self.cloud_gateway.is_none()
            && self
                .api_key_source
                .as_ref()
                .is_none_or(|source| source.sends_api_key())
    }
}
