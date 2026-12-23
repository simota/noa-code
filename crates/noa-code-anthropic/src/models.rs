use std::borrow::Cow;
use std::collections::BTreeSet;
use std::time::Duration;

use futures_util::StreamExt;
use noa_code_core::ModelError;
use reqwest::{Client, RequestBuilder, Url, redirect};
use serde_json::Value;

use super::{API_VERSION, AnthropicClient, CustomHeaders};

const MODEL_LIMIT: usize = 1000;
pub const MAX_GATEWAY_MODEL_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayModel {
    pub id: String,
    pub display_name: Option<String>,
    pub description: Option<String>,
}

pub struct GatewayModelCatalog<'a> {
    client: Cow<'a, AnthropicClient>,
    endpoint: Url,
}

impl AnthropicClient {
    pub fn gateway_model_catalog(&self) -> Result<Option<GatewayModelCatalog<'_>>, ModelError> {
        let client = self.gateway_snapshot(None)?;
        if client.cloud_gateway.is_some() {
            return Ok(None);
        }
        let Some(mut endpoint) = Url::parse(&client.base_url).ok() else {
            return Ok(None);
        };
        if !matches!(endpoint.scheme(), "http" | "https")
            || endpoint
                .host_str()
                .is_none_or(|host| host.trim_end_matches('.') == "api.anthropic.com")
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || client.api_key.is_empty()
                && client.auth_token.is_empty()
                && client.api_key_source.is_none()
        {
            return Ok(None);
        }
        endpoint
            .path_segments_mut()
            .expect("HTTP URL")
            .pop_if_empty()
            .extend(["v1", "models"]);
        Ok(Some(GatewayModelCatalog { client, endpoint }))
    }
}

impl GatewayModelCatalog<'_> {
    pub fn endpoint(&self) -> &Url {
        &self.endpoint
    }

    async fn request(&self, http: &Client) -> Result<RequestBuilder, ModelError> {
        let client = &self.client;
        let mut headers = CustomHeaders::for_discovery(&client.custom_headers, &client.auth_token)?;
        if let Some(source) = &client.api_key_source {
            headers.add_helper_key(&source.key(None).await?, true)?;
        }
        let mut endpoint = self.endpoint.clone();
        endpoint.set_query(Some("limit=1000"));
        let mut request = http.get(endpoint);
        if !headers.values.contains_key("anthropic-version") {
            request = request.header("anthropic-version", API_VERSION);
        }
        if !client.api_key.is_empty() && !headers.values.contains_key("x-api-key") {
            request = request.header("x-api-key", &client.api_key);
        }
        Ok(request.headers(headers.values))
    }

    pub async fn list(&self, timeout: Duration) -> Result<Vec<GatewayModel>, ModelError> {
        let transport = || ModelError::Transport("could not load gateway models".into());
        let invalid = || ModelError::Protocol("invalid gateway models response".into());
        tokio::time::timeout(timeout, async {
            let http = Client::builder()
                .redirect(redirect::Policy::none())
                .build()
                .map_err(|_| transport())?;
            let response = self
                .request(&http)
                .await?
                .send()
                .await
                .map_err(|_| transport())?;
            if !response.status().is_success() {
                return Err(transport());
            }
            let mut chunks = response.bytes_stream();
            let mut bytes = Vec::new();
            while let Some(chunk) = chunks.next().await {
                let chunk = chunk.map_err(|_| transport())?;
                if bytes.len() + chunk.len() > MAX_GATEWAY_MODEL_RESPONSE_BYTES {
                    return Err(invalid());
                }
                bytes.extend_from_slice(&chunk);
            }
            let value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
            parse_gateway_models(&value).ok_or_else(invalid)
        })
        .await
        .map_err(|_| transport())?
    }
}

pub fn parse_gateway_models(value: &Value) -> Option<Vec<GatewayModel>> {
    let mut seen = BTreeSet::new();
    Some(
        value["data"]
            .as_array()?
            .iter()
            .take(MODEL_LIMIT)
            .filter_map(|entry| {
                let id = entry["id"].as_str()?;
                let lowercase = id.to_ascii_lowercase();
                if !(lowercase.contains("claude") || lowercase.contains("anthropic"))
                    || !seen.insert(id)
                {
                    return None;
                }
                let text = |field| {
                    let value = entry[field]
                        .as_str()?
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    (!value.is_empty()).then_some(value)
                };
                Some(GatewayModel {
                    id: id.to_owned(),
                    display_name: text("display_name"),
                    description: text("description"),
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CloudGateway, CloudGatewayProtocol, DEFAULT_BASE_URL};
    use serde_json::json;

    #[tokio::test]
    async fn discovery_uses_the_configured_prefix_and_the_effective_credential_headers() {
        let client = AnthropicClient::new(
            "api-key-fixture".into(),
            "https://proxy.example.test/claude/".into(),
        )
        .with_auth_token("bearer-fixture".into())
        .with_custom_headers(
            "Authorization: Bearer override-fixture\nX-Api-Key: \nX-Proxy-Tenant: test".into(),
        );
        let catalog = client.gateway_model_catalog().unwrap().unwrap();
        let request = catalog
            .request(&Client::new())
            .await
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(request.method(), reqwest::Method::GET);
        assert_eq!(
            request.url().as_str(),
            "https://proxy.example.test/claude/v1/models?limit=1000"
        );
        assert_eq!(
            request.headers()["authorization"],
            "Bearer override-fixture"
        );
        assert_eq!(request.headers()["x-api-key"], "api-key-fixture");
        assert_eq!(request.headers()["x-proxy-tenant"], "test");
        assert_eq!(request.headers()["anthropic-version"], API_VERSION);
        assert!(request.body().is_none());

        for base in [DEFAULT_BASE_URL, "https://api.anthropic.com./proxy"] {
            assert!(
                AnthropicClient::new("fixture".into(), base.into())
                    .gateway_model_catalog()
                    .unwrap()
                    .is_none()
            );
        }
        let custom_only = AnthropicClient::new(String::new(), "https://proxy.example.test".into())
            .with_custom_headers("Authorization: Bearer custom-fixture".into());
        assert!(custom_only.gateway_model_catalog().unwrap().is_none());

        let bedrock = "https://bedrock-runtime.us-east-1.amazonaws.com";
        let cloud = AnthropicClient::new(String::new(), bedrock.into())
            .with_auth_token("bedrock-fixture".into())
            .with_cloud_gateway(Some(
                CloudGateway::new(bedrock, CloudGatewayProtocol::Bedrock).unwrap(),
            ));
        assert!(cloud.gateway_model_catalog().unwrap().is_none());
    }

    #[test]
    fn catalog_keeps_provider_prefixed_ids_and_normalizes_descriptions() {
        let models = parse_gateway_models(&json!({"data": [
            {"id": "bedrock/Anthropic.claude-sonnet-4-6", "display_name": "Team Sonnet", "description": "First\nsecond\tthird"},
            {"id": "unrelated-model"},
            {"id": "bedrock/Anthropic.claude-sonnet-4-6", "display_name": "Duplicate"},
            {"id": "vertex/Claude.preview"},
            {"display_name": "Missing ID"}
        ]})).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "bedrock/Anthropic.claude-sonnet-4-6");
        assert_eq!(models[0].display_name.as_deref(), Some("Team Sonnet"));
        assert_eq!(models[0].description.as_deref(), Some("First second third"));
        assert_eq!(models[1].id, "vertex/Claude.preview");
        assert!(models[1].display_name.is_none());
        assert!(parse_gateway_models(&json!({"models": []})).is_none());
    }
}
