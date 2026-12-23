use std::collections::BTreeMap;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::Arc;

use noa_code_anthropic::{
    ApiKeySource, AwsAuthConfig, AwsCredentialProvider, BedrockRegion, BedrockRegionSource,
    CloudGateway, CloudGatewayProtocol, GatewayConnection, ModelAvailability,
    strip_extended_context_suffix,
};
use noa_code_core::ModelError;
use serde_json::{Value, json};

use super::{ANTHROPIC_API_KEY, Backend, CloudStatus, SdkKeySource};
use crate::api_key_helper::ApiKeyHelper;

#[derive(Clone)]
pub(crate) struct GatewaySnapshot {
    pub(super) key: String,
    pub(super) key_source: SdkKeySource,
    pub(super) base: String,
    pub(super) cloud_gateway: Option<CloudGateway>,
    pub(super) custom_headers: String,
    pub(super) auth_token: String,
    pub(super) helper: Option<Arc<ApiKeyHelper>>,
    pub(super) aws_credentials: Option<Arc<AwsCredentialProvider>>,
    pub(super) model_availability: ModelAvailability,
}

impl GatewaySnapshot {
    pub(super) fn connection_status(
        &self,
        model: &str,
        overrides: &BTreeMap<String, String>,
    ) -> Option<CloudStatus> {
        if let Some(gateway) = &self.cloud_gateway {
            return Some(cloud_status(gateway, overrides, model));
        }
        let field = self.helper.as_ref()?.profile_status_field()?;
        Some(CloudStatus {
            model: model.into(),
            fields: vec![("API provider", Backend::Anthropic.name().into()), field],
        })
    }

    pub(crate) fn uses_federation(&self) -> bool {
        self.helper
            .as_ref()
            .is_some_and(|helper| helper.is_federated())
    }

    pub(crate) async fn with_worker_token(mut self) -> Result<Self, ModelError> {
        if self.uses_federation() {
            let helper = self.helper.take().expect("federated token source");
            self.auth_token = helper.key(None).await?.to_string();
        }
        Ok(self)
    }

    pub(crate) fn encode(&self) -> Value {
        let cloud = self.cloud_gateway.as_ref().map(encode_cloud_gateway);
        json!({
            "key": self.key,
            "key_source": self.key_source.name(),
            "base": self.base,
            "cloud": cloud,
            "custom_headers": self.custom_headers,
            "auth_token": self.auth_token,
            "api_key_helper": self.helper.as_deref().map(ApiKeyHelper::encode),
            "aws_credentials": self.aws_credentials.as_ref().map(|provider| encode_aws_config(provider.config())),
        })
    }

    pub(crate) fn decode(value: &Value, previous: Option<&Self>) -> io::Result<Self> {
        let string = |name| {
            value[name]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(invalid_connection)
        };
        let optional_string = |name| {
            if value[name].is_null() {
                Ok(String::new())
            } else {
                string(name)
            }
        };
        let base = string("base")?;
        let cloud_gateway = decode_cloud_gateway(&value["cloud"], &base)?;
        let helper = match previous
            .filter(|old| old.base == base)
            .and_then(|old| old.helper.as_ref())
        {
            Some(old) if old.encode() == value["api_key_helper"] => Some(old.clone()),
            _ => ApiKeyHelper::decode(&value["api_key_helper"])?,
        };
        let aws_credentials = match &value["aws_credentials"] {
            Value::Null => None,
            encoded => Some(
                previous
                    .and_then(|old| old.aws_credentials.as_ref())
                    .filter(|old| encode_aws_config(old.config()) == *encoded)
                    .cloned()
                    .map_or_else(
                        || decode_aws_config(encoded).map(super::aws_credential_provider),
                        Ok,
                    )?,
            ),
        };
        let key = string("key")?;
        let key_source = match value.get("key_source") {
            None => SdkKeySource::configured(!key.is_empty(), helper.is_some()),
            Some(source) => match source.as_str() {
                Some(ANTHROPIC_API_KEY) => SdkKeySource::Key,
                Some("apiKeyHelper") => SdkKeySource::Helper,
                Some("none") => SdkKeySource::None,
                _ => return Err(invalid_connection()),
            },
        };
        Ok(Self {
            key,
            key_source,
            base,
            cloud_gateway,
            custom_headers: optional_string("custom_headers")?,
            auth_token: optional_string("auth_token")?,
            helper,
            aws_credentials,
            model_availability: ModelAvailability::default(),
        })
    }

    pub(super) fn provider_connection(self) -> GatewayConnection {
        GatewayConnection {
            base_url: self.base,
            cloud_gateway: self.cloud_gateway,
            api_key: self.key,
            custom_headers: self.custom_headers,
            auth_token: self.auth_token,
            api_key_source: self.helper.map(|source| source as Arc<dyn ApiKeySource>),
            aws_credentials: self.aws_credentials,
            model_availability: self.model_availability,
        }
    }
}

fn invalid_connection() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid worker API connection")
}

fn encode_cloud_gateway(gateway: &CloudGateway) -> Value {
    match gateway.protocol() {
        CloudGatewayProtocol::Bedrock | CloudGatewayProtocol::Mantle => {
            let provider = if gateway.protocol() == &CloudGatewayProtocol::Mantle {
                "mantle"
            } else {
                "bedrock"
            };
            let mut wire = json!({"provider":provider});
            if gateway.mantle_alongside_invoke() {
                wire["mantle_alongside_invoke"] = json!(true);
            }
            if let Some(tier) = gateway.bedrock_service_tier() {
                wire["service_tier"] = json!(tier);
            }
            if let Some(region) = gateway.bedrock_region() {
                wire["region"] = json!(region.name);
                wire["region_from_default"] = json!(region.source == BedrockRegionSource::Default);
                if let Some(source) = match region.source {
                    BedrockRegionSource::SharedCredentials => Some("shared_credentials"),
                    BedrockRegionSource::SharedConfig => Some("shared_config"),
                    BedrockRegionSource::Environment | BedrockRegionSource::Default => None,
                } {
                    wire["region_source"] = json!(source);
                }
            }
            if let Some((model, region)) = gateway.bedrock_small_model_region() {
                wire["small_model_region"] = json!({"model": model, "region": region});
            }
            wire
        }
        CloudGatewayProtocol::Vertex { project, region } => {
            let mut wire = json!({"provider":"vertex","project":project,"region":region});
            if let Some((by_model, regional_endpoints)) = gateway.vertex_model_regions() {
                wire["model_regions"] = json!(by_model);
                wire["regional_endpoints"] = json!(regional_endpoints);
            }
            wire
        }
        CloudGatewayProtocol::Foundry { resource } => {
            json!({"provider":"foundry","resource":resource})
        }
        CloudGatewayProtocol::ClaudeAws {
            workspace,
            region,
            custom_base,
            skip_auth,
        } => {
            json!({"provider":"claude_aws", "workspace":workspace, "region":region,
                "custom_base":custom_base, "skip_auth":skip_auth})
        }
        CloudGatewayProtocol::ClaudeGoogleCloud {
            project,
            workspace,
            location,
            custom_base,
            skip_auth,
        } => {
            json!({"provider":"claude_google_cloud", "project":project,
                "workspace":workspace, "location":location,
                "custom_base":custom_base, "skip_auth":skip_auth})
        }
    }
}

fn decode_cloud_gateway(cloud: &Value, base: &str) -> io::Result<Option<CloudGateway>> {
    if cloud.is_null() {
        return Ok(None);
    }
    let invalid = invalid_connection;
    let protocol = match cloud["provider"].as_str() {
        Some("bedrock") => CloudGatewayProtocol::Bedrock,
        Some("mantle") => CloudGatewayProtocol::Mantle,
        Some("vertex") => CloudGatewayProtocol::Vertex {
            project: cloud["project"].as_str().ok_or_else(invalid)?.to_owned(),
            region: cloud["region"].as_str().ok_or_else(invalid)?.to_owned(),
        },
        Some("foundry") => CloudGatewayProtocol::Foundry {
            resource: serde_json::from_value(cloud["resource"].clone()).map_err(|_| invalid())?,
        },
        Some("claude_aws") => CloudGatewayProtocol::ClaudeAws {
            workspace: cloud["workspace"].as_str().ok_or_else(invalid)?.to_owned(),
            region: cloud["region"].as_str().ok_or_else(invalid)?.to_owned(),
            custom_base: cloud["custom_base"].as_bool().ok_or_else(invalid)?,
            skip_auth: cloud["skip_auth"].as_bool().ok_or_else(invalid)?,
        },
        Some("claude_google_cloud") => CloudGatewayProtocol::ClaudeGoogleCloud {
            project: serde_json::from_value(cloud["project"].clone()).map_err(|_| invalid())?,
            workspace: serde_json::from_value(cloud["workspace"].clone()).map_err(|_| invalid())?,
            location: cloud["location"].as_str().ok_or_else(invalid)?.to_owned(),
            custom_base: cloud["custom_base"].as_bool().ok_or_else(invalid)?,
            skip_auth: cloud["skip_auth"].as_bool().ok_or_else(invalid)?,
        },
        _ => return Err(invalid()),
    };
    let mut gateway = CloudGateway::new(base, protocol).map_err(|_| invalid())?;
    if let Some(tier) = cloud.get("service_tier") {
        gateway = gateway
            .with_bedrock_service_tier(tier.as_str().ok_or_else(invalid)?.to_owned())
            .map_err(|_| invalid())?;
    }
    if matches!(
        gateway.protocol(),
        CloudGatewayProtocol::Bedrock | CloudGatewayProtocol::Mantle
    ) && let Some(name) = cloud["region"].as_str()
    {
        gateway = gateway.with_bedrock_region(BedrockRegion {
            name: name.to_owned(),
            source: match cloud["region_source"].as_str() {
                Some("shared_credentials") => BedrockRegionSource::SharedCredentials,
                Some("shared_config") => BedrockRegionSource::SharedConfig,
                None if cloud["region_from_default"] == true => BedrockRegionSource::Default,
                None => BedrockRegionSource::Environment,
                Some(_) => return Err(invalid()),
            },
        });
    }
    if cloud["mantle_alongside_invoke"] == true {
        gateway = gateway
            .with_mantle_alongside_invoke()
            .map_err(|_| invalid())?;
    }
    if let Some(regions) = cloud.get("model_regions") {
        let regions = serde_json::from_value(regions.clone()).map_err(|_| invalid())?;
        let regional_endpoints = cloud["regional_endpoints"].as_bool().ok_or_else(invalid)?;
        gateway = gateway
            .with_vertex_model_regions(regions, regional_endpoints)
            .map_err(|_| invalid())?;
    }
    if let Some(small_model) = cloud.get("small_model_region") {
        let model = small_model["model"].as_str().ok_or_else(invalid)?;
        let region = small_model["region"].as_str().ok_or_else(invalid)?;
        gateway = gateway
            .with_bedrock_small_model_region(model.to_owned(), region.to_owned())
            .map_err(|_| invalid())?;
    }
    Ok(Some(gateway))
}

pub(super) fn cloud_status(
    gateway: &CloudGateway,
    overrides: &BTreeMap<String, String>,
    model: &str,
) -> CloudStatus {
    let id = strip_extended_context_suffix(model).unwrap_or(model);
    let target = overrides.get(id);
    CloudStatus::from_gateway(
        gateway,
        target.map_or(model, String::as_str),
        target.is_some(),
    )
}

pub(crate) fn aws_credential_provider(config: AwsAuthConfig) -> Arc<AwsCredentialProvider> {
    Arc::new(AwsCredentialProvider::new(
        config,
        Arc::new(crate::api_key_helper::auth_output),
    ))
}

fn encode_aws_config(config: &AwsAuthConfig) -> Value {
    json!({
        "environment": config.environment,
        "cwd": config.cwd.as_os_str().as_encoded_bytes(),
        "region": config.region,
        "credential_export": config.credential_export,
        "auth_refresh": config.auth_refresh,
    })
}

fn decode_aws_config(value: &Value) -> io::Result<AwsAuthConfig> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid worker AWS credentials");
    let field = |name: &str| value[name].clone();
    let cwd: Vec<u8> = serde_json::from_value(field("cwd")).map_err(|_| invalid())?;
    Ok(AwsAuthConfig {
        environment: serde_json::from_value(field("environment")).map_err(|_| invalid())?,
        cwd: PathBuf::from(std::ffi::OsString::from_vec(cwd)),
        region: value["region"].as_str().ok_or_else(invalid)?.to_owned(),
        credential_export: serde_json::from_value(field("credential_export"))
            .map_err(|_| invalid())?,
        auth_refresh: serde_json::from_value(field("auth_refresh")).map_err(|_| invalid())?,
    })
}
