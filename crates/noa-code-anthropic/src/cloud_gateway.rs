use std::collections::BTreeMap;

use noa_code_core::{ModelError, encode_base64};
use reqwest::Url;
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloudGatewayProtocol {
    Bedrock,
    Mantle,
    Vertex {
        project: String,
        region: String,
    },
    Foundry {
        resource: Option<String>,
    },
    ClaudeAws {
        workspace: String,
        region: String,
        custom_base: bool,
        skip_auth: bool,
    },
    ClaudeGoogleCloud {
        project: Option<String>,
        workspace: Option<String>,
        location: String,
        custom_base: bool,
        skip_auth: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudGateway {
    base: Url,
    protocol: CloudGatewayProtocol,
    vertex_regions: Option<VertexModelRegions>,
    bedrock_region: Option<BedrockRegion>,
    bedrock_small_model_region: Option<(String, String)>,
    bedrock_service_tier: Option<String>,
    mantle_alongside_invoke: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BedrockRegion {
    pub name: String,
    pub source: BedrockRegionSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BedrockRegionSource {
    Environment,
    SharedCredentials,
    SharedConfig,
    Default,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct VertexModelRegions {
    by_model: BTreeMap<String, String>,
    regional_endpoints: bool,
}

impl CloudGateway {
    pub fn new(base: &str, protocol: CloudGatewayProtocol) -> Result<Self, ModelError> {
        if let CloudGatewayProtocol::ClaudeAws {
            workspace, region, ..
        } = &protocol
        {
            let valid_workspace = !workspace.trim().is_empty()
                && reqwest::header::HeaderValue::from_str(workspace)
                    .is_ok_and(|value| value.to_str().is_ok());
            if !valid_workspace || !valid_bedrock_region(region) {
                return Err(ModelError::Protocol(
                    "invalid Claude Platform on AWS workspace or region".into(),
                ));
            }
        }
        let base = Url::parse(base)
            .ok()
            .filter(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.fragment().is_none()
                    && url.username().is_empty()
                    && url.password().is_none()
            })
            .ok_or_else(|| ModelError::Protocol("invalid cloud gateway URL".into()))?;
        Ok(Self {
            base,
            protocol,
            vertex_regions: None,
            bedrock_region: None,
            bedrock_small_model_region: None,
            bedrock_service_tier: None,
            mantle_alongside_invoke: false,
        })
    }

    pub fn protocol(&self) -> &CloudGatewayProtocol {
        &self.protocol
    }

    pub fn base_url(&self) -> &Url {
        &self.base
    }

    pub(super) fn is_proxied(&self) -> bool {
        let host = self
            .base
            .host_str()
            .unwrap_or_default()
            .trim_end_matches('.');
        let provider_host = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
        match &self.protocol {
            CloudGatewayProtocol::Bedrock | CloudGatewayProtocol::Mantle => {
                !provider_host("amazonaws.com")
            }
            CloudGatewayProtocol::Vertex { .. } => !provider_host("googleapis.com"),
            CloudGatewayProtocol::Foundry { .. } => true,
            CloudGatewayProtocol::ClaudeAws { custom_base, .. }
            | CloudGatewayProtocol::ClaudeGoogleCloud { custom_base, .. } => *custom_base,
        }
    }

    pub fn with_mantle_alongside_invoke(mut self) -> Result<Self, ModelError> {
        if self.protocol != CloudGatewayProtocol::Bedrock
            || !self
                .bedrock_region
                .as_ref()
                .is_some_and(|region| valid_bedrock_region(&region.name))
        {
            return Err(ModelError::Protocol(
                "Mantle requires a native Bedrock route".into(),
            ));
        }
        self.mantle_alongside_invoke = true;
        Ok(self)
    }

    pub fn mantle_alongside_invoke(&self) -> bool {
        self.mantle_alongside_invoke
    }

    pub fn uses_mantle(&self, model: &str) -> bool {
        self.protocol == CloudGatewayProtocol::Mantle
            || self.mantle_alongside_invoke && is_mantle_model(model)
    }

    pub fn mantle_model<'a>(&self, model: &'a str, explicit: bool) -> std::borrow::Cow<'a, str> {
        if self.protocol == CloudGatewayProtocol::Mantle
            && !explicit
            && matches!(
                model,
                "claude-opus-4-6"
                    | "claude-opus-4-7"
                    | "claude-opus-4-8"
                    | "claude-opus-5"
                    | "claude-opus-5-5"
                    | "claude-sonnet-4-6"
                    | "claude-sonnet-5"
                    | "claude-sonnet-5-5"
                    | "claude-haiku-4-5"
                    | "claude-haiku-5-5"
                    | "claude-fable-5"
                    | "claude-fable-5-1"
                    | "claude-fable-5-2"
            )
        {
            format!("anthropic.{model}").into()
        } else {
            model.into()
        }
    }

    pub fn with_bedrock_region(mut self, region: BedrockRegion) -> Self {
        self.bedrock_region = Some(region);
        self
    }

    pub fn bedrock_region(&self) -> Option<&BedrockRegion> {
        self.bedrock_region.as_ref()
    }

    pub fn with_bedrock_service_tier(mut self, tier: String) -> Result<Self, ModelError> {
        if self.protocol != CloudGatewayProtocol::Bedrock {
            return Err(ModelError::Protocol(
                "service tier requires the Bedrock Invoke API".into(),
            ));
        }
        self.bedrock_service_tier = (!tier.is_empty()).then_some(tier);
        Ok(self)
    }

    pub fn bedrock_service_tier(&self) -> Option<&str> {
        self.bedrock_service_tier.as_deref()
    }

    pub fn with_bedrock_small_model_region(
        mut self,
        model: String,
        region: String,
    ) -> Result<Self, ModelError> {
        if !self.is_bedrock() || model.trim().is_empty() || !valid_bedrock_region(&region) {
            return Err(ModelError::Protocol(
                "invalid Bedrock small model region".into(),
            ));
        }
        self.bedrock_small_model_region = Some((model, region));
        Ok(self)
    }

    pub fn bedrock_small_model_region(&self) -> Option<(&str, &str)> {
        self.bedrock_small_model_region
            .as_ref()
            .map(|(model, region)| (model.as_str(), region.as_str()))
    }

    pub fn bedrock_location(&self, model: &str) -> Option<&str> {
        self.bedrock_small_model_region()
            .filter(|(small_model, _)| *small_model == model)
            .map(|(_, region)| region)
            .or_else(|| self.bedrock_region().map(|region| region.name.as_str()))
    }

    pub fn with_vertex_model_regions(
        mut self,
        by_model: BTreeMap<String, String>,
        regional_endpoints: bool,
    ) -> Result<Self, ModelError> {
        if by_model.is_empty() {
            return Ok(self);
        }
        if !matches!(self.protocol, CloudGatewayProtocol::Vertex { .. })
            || !by_model.values().all(|region| valid_vertex_region(region))
        {
            return Err(ModelError::Protocol("invalid Vertex model regions".into()));
        }
        self.vertex_regions = Some(VertexModelRegions {
            by_model,
            regional_endpoints,
        });
        Ok(self)
    }

    pub fn vertex_model_regions(&self) -> Option<(&BTreeMap<String, String>, bool)> {
        self.vertex_regions
            .as_ref()
            .map(|regions| (&regions.by_model, regions.regional_endpoints))
    }

    pub fn vertex_location(&self, model: &str) -> Option<&str> {
        let CloudGatewayProtocol::Vertex { region, .. } = &self.protocol else {
            return None;
        };
        Some(
            self.vertex_regions
                .as_ref()
                .and_then(|regions| regions.by_model.get(vertex_model_key(model)))
                .map_or(region, String::as_str),
        )
    }

    pub(super) fn is_bedrock(&self) -> bool {
        matches!(
            self.protocol,
            CloudGatewayProtocol::Bedrock | CloudGatewayProtocol::Mantle
        )
    }

    pub(super) fn request(
        &self,
        client: &reqwest::Client,
        suffix: &str,
        mut body: Value,
        betas: &str,
        provider_model_override: bool,
    ) -> reqwest::RequestBuilder {
        let model = body["model"]
            .as_str()
            .expect("cloud request model")
            .to_owned();
        let stream = body["stream"] == true;
        let count = suffix == "/count_tokens";
        let mut url = self.base.clone();
        if self.uses_mantle(&model) {
            if let Some(location) = self.bedrock_location(&model)
                && (self.mantle_alongside_invoke
                    || self
                        .bedrock_region()
                        .is_none_or(|region| location != region.name))
            {
                url = Url::parse(&mantle_endpoint(location)).expect("validated Mantle region");
            }
            body["model"] = json!(self.mantle_model(&model, provider_model_override));
            return native_messages(client, url, suffix, body, betas, "2023-06-01");
        }
        match &self.protocol {
            CloudGatewayProtocol::Bedrock => {
                if let Some(location) = self.bedrock_location(&model)
                    && self
                        .bedrock_region()
                        .is_none_or(|region| location != region.name)
                {
                    url =
                        Url::parse(&bedrock_endpoint(location)).expect("validated Bedrock region");
                }
                let operation = match (count, stream) {
                    (true, _) => "count-tokens",
                    (_, true) => "invoke-with-response-stream",
                    _ => "invoke",
                };
                url.path_segments_mut()
                    .expect("HTTP gateway URL")
                    .pop_if_empty()
                    .extend(["model", &model, operation]);
                let fields = body.as_object_mut().expect("cloud request object");
                fields.remove("model");
                fields.remove("stream");
                fields.remove("cache_control");
                fields.insert("anthropic_version".into(), json!("bedrock-2023-05-31"));
                if !betas.is_empty() {
                    fields.insert(
                        "anthropic_beta".into(),
                        json!(betas.split(',').collect::<Vec<_>>()),
                    );
                }
                if count {
                    body["max_tokens"] = json!(1);
                    let input = encode_base64(&serde_json::to_vec(&body).expect("JSON request"));
                    body = json!({"input":{"invokeModel":{"body":input}}});
                }
                let request = client.post(url).json(&body);
                if stream {
                    request
                        .header("accept", "application/vnd.amazon.eventstream")
                        .header("x-amzn-bedrock-accept", "application/json")
                } else {
                    request.header("accept", "application/json")
                }
            }
            CloudGatewayProtocol::Vertex { project, region } => {
                let model = vertex_model_id(&model, provider_model_override);
                let location = self.vertex_location(model).expect("Vertex location");
                if self
                    .vertex_regions
                    .as_ref()
                    .is_some_and(|regions| regions.regional_endpoints)
                    && location != region.as_str()
                {
                    url = Url::parse(&vertex_endpoint(location)).expect("validated Vertex region");
                }
                let method = if count {
                    body["model"] = json!(model);
                    "count-tokens:rawPredict".to_owned()
                } else {
                    body.as_object_mut()
                        .expect("cloud request object")
                        .remove("model");
                    let operation = if stream {
                        "streamRawPredict"
                    } else {
                        "rawPredict"
                    };
                    format!("{model}:{operation}")
                };
                url.path_segments_mut()
                    .expect("HTTP gateway URL")
                    .pop_if_empty()
                    .extend([
                        "projects",
                        project,
                        "locations",
                        location,
                        "publishers",
                        "anthropic",
                        "models",
                        &method,
                    ]);
                body["anthropic_version"] = json!("vertex-2023-10-16");
                let request = client
                    .post(url)
                    .header("anthropic-version", "vertex-2023-10-16")
                    .json(&body);
                if betas.is_empty() {
                    request
                } else {
                    request.header("anthropic-beta", betas)
                }
            }
            CloudGatewayProtocol::Foundry { .. } => {
                native_messages(client, url, suffix, body, betas, "2023-06-01")
            }
            CloudGatewayProtocol::ClaudeAws { .. }
            | CloudGatewayProtocol::ClaudeGoogleCloud { .. } => {
                native_messages(client, url, suffix, body, betas, super::API_VERSION)
            }
            CloudGatewayProtocol::Mantle => unreachable!("Mantle request already routed"),
        }
    }
}

fn native_messages(
    client: &reqwest::Client,
    mut url: Url,
    suffix: &str,
    body: Value,
    betas: &str,
    version: &str,
) -> reqwest::RequestBuilder {
    {
        let mut segments = url.path_segments_mut().expect("HTTP gateway URL");
        segments.pop_if_empty().extend(["v1", "messages"]);
        if suffix == "/count_tokens" {
            segments.push("count_tokens");
        }
    }
    if suffix == "?beta=true" {
        url.query_pairs_mut().append_pair("beta", "true");
    }
    let request = client
        .post(url)
        .header("anthropic-version", version)
        .json(&body);
    if betas.is_empty() {
        request
    } else {
        request.header("anthropic-beta", betas)
    }
}

pub fn mantle_endpoint(region: &str) -> String {
    format!("https://bedrock-mantle.{region}.api.aws/anthropic")
}

pub fn is_mantle_model(model: &str) -> bool {
    model
        .strip_prefix("anthropic.claude-")
        .is_some_and(|suffix| {
            let Some((name, version)) = suffix.split_once('-') else {
                return false;
            };
            matches!(name, "opus" | "sonnet" | "haiku" | "fable" | "mythos")
                && version.split('-').all(|part| {
                    (1..=2).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
                })
        })
}

pub fn valid_bedrock_region(region: &str) -> bool {
    region.rsplit_once('-').is_some_and(|(location, number)| {
        !number.is_empty()
            && number.bytes().all(|byte| byte.is_ascii_digit())
            && location.contains('-')
            && location.split('-').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            })
    })
}

pub fn bedrock_endpoint(region: &str) -> String {
    let suffix = if region.starts_with("cn-") {
        "amazonaws.com.cn"
    } else {
        "amazonaws.com"
    };
    format!("https://bedrock-runtime.{region}.{suffix}")
}

pub fn valid_vertex_region(region: &str) -> bool {
    region.split('-').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    })
}

pub fn vertex_endpoint(location: &str) -> String {
    match location {
        "global" => "https://aiplatform.googleapis.com/v1".into(),
        "us" | "eu" => format!("https://aiplatform.{location}.rep.googleapis.com/v1"),
        region => format!("https://{region}-aiplatform.googleapis.com/v1"),
    }
}

pub fn vertex_model_id(model: &str, provider_model_override: bool) -> &str {
    if provider_model_override {
        return model;
    }
    match model {
        "claude-3-5-haiku-20241022" => "claude-3-5-haiku@20241022",
        "claude-3-5-sonnet-20240620" => "claude-3-5-sonnet@20240620",
        "claude-3-5-sonnet-20241022" => "claude-3-5-sonnet-v2@20241022",
        "claude-3-7-sonnet-20250219" => "claude-3-7-sonnet@20250219",
        "claude-opus-4-20250514" => "claude-opus-4@20250514",
        "claude-sonnet-4-20250514" => "claude-sonnet-4@20250514",
        "claude-opus-4-1-20250805" => "claude-opus-4-1@20250805",
        "claude-sonnet-4-5-20250929" => "claude-sonnet-4-5@20250929",
        "claude-haiku-4-5-20251001" => "claude-haiku-4-5@20251001",
        "claude-opus-4-5-20251101" => "claude-opus-4-5@20251101",
        _ => model,
    }
}

fn vertex_model_key(model: &str) -> &str {
    let base = model
        .rsplit_once(['@', '-'])
        .filter(|(_, date)| date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit()))
        .map_or(model, |(base, _)| base);
    if base == "claude-3-5-sonnet-v2" {
        "claude-3-5-sonnet"
    } else {
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertex_model_region_applies_to_streams_probes_and_count_tokens() {
        let client = reqwest::Client::new();
        let protocol = CloudGatewayProtocol::Vertex {
            project: "fixture-project".into(),
            region: "global".into(),
        };
        for (base, automatic, root) in [
            (
                "https://aiplatform.googleapis.com/v1",
                true,
                "https://europe-west1-aiplatform.googleapis.com/v1",
            ),
            (
                "https://gateway.example.test/vertex/v1",
                false,
                "https://gateway.example.test/vertex/v1",
            ),
        ] {
            let gateway = CloudGateway::new(base, protocol.clone())
                .unwrap()
                .with_vertex_model_regions(
                    BTreeMap::from([("claude-sonnet-4-5".into(), "europe-west1".into())]),
                    automatic,
                )
                .unwrap();
            for (suffix, streaming, method) in [
                ("", true, "claude-sonnet-4-5@20250929:streamRawPredict"),
                ("?beta=true", false, "claude-sonnet-4-5@20250929:rawPredict"),
                ("/count_tokens", false, "count-tokens:rawPredict"),
            ] {
                let request = gateway
                    .request(
                        &client,
                        suffix,
                        json!({"model":"claude-sonnet-4-5-20250929","stream":streaming}),
                        "",
                        false,
                    )
                    .build()
                    .unwrap();
                assert_eq!(
                    request.url().as_str(),
                    format!(
                        "{root}/projects/fixture-project/locations/europe-west1/publishers/anthropic/models/{method}"
                    )
                );
                let body: Value =
                    serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
                if suffix == "/count_tokens" {
                    assert_eq!(body["model"], "claude-sonnet-4-5@20250929");
                } else {
                    assert!(body["model"].is_null());
                }
            }
            let fallback = gateway
                .request(
                    &client,
                    "",
                    json!({"model":"claude-opus-5-5","stream":true}),
                    "",
                    false,
                )
                .build()
                .unwrap();
            assert_eq!(
                fallback.url().as_str(),
                format!(
                    "{base}/projects/fixture-project/locations/global/publishers/anthropic/models/claude-opus-5-5:streamRawPredict"
                )
            );
        }
    }

    #[test]
    fn vertex_routes_dated_native_ids_and_preserves_explicit_model_overrides() {
        let gateway = CloudGateway::new(
            "https://aiplatform.googleapis.com/v1",
            CloudGatewayProtocol::Vertex {
                project: "fixture-project".into(),
                region: "global".into(),
            },
        )
        .unwrap()
        .with_vertex_model_regions(
            BTreeMap::from([("claude-3-5-sonnet".into(), "us".into())]),
            true,
        )
        .unwrap();
        let client = reqwest::Client::new();
        for (model, overridden, expected) in [
            (
                "claude-3-5-sonnet-20241022",
                false,
                "claude-3-5-sonnet-v2@20241022",
            ),
            (
                "claude-3-5-sonnet-v2@20241022",
                false,
                "claude-3-5-sonnet-v2@20241022",
            ),
            (
                "claude-3-5-sonnet-20241022",
                true,
                "claude-3-5-sonnet-20241022",
            ),
        ] {
            let request = gateway
                .request(
                    &client,
                    "",
                    json!({"model":model,"stream":true}),
                    "",
                    overridden,
                )
                .build()
                .unwrap();
            assert_eq!(
                request.url().as_str(),
                format!(
                    "https://aiplatform.us.rep.googleapis.com/v1/projects/fixture-project/locations/us/publishers/anthropic/models/{expected}:streamRawPredict"
                )
            );
        }
    }
}
