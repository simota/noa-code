use noa_code_anthropic::{
    AwsAuthConfig, BedrockRegion, CloudGateway, CloudGatewayProtocol, bedrock_endpoint,
    gateway_headers_authenticate, mantle_endpoint, valid_bedrock_region, valid_vertex_region,
    vertex_endpoint,
};

use super::aws::{aws_auth_config, bedrock_also_uses_mantle, bedrock_region};
use super::claude_platform::{
    claude_aws_authentication, claude_aws_endpoint, claude_google_cloud_destination,
};
use super::environment::{
    BEDROCK_API_KEY, BEDROCK_SERVICE_TIER, BEDROCK_SMALL_MODEL_REGION, CLAUDE_AWS_WORKSPACE,
    VERTEX_MODEL_REGIONS, VERTEX_PROJECT,
};
use super::foundry::{foundry_authentication, foundry_destination};
use super::{
    CloudProvider, cloud_gateway_default_model, google::vertex_region, non_empty, switched_on,
    value,
};
use crate::settings::{GatewaySettings, pinned_small_model};

pub(in crate::providers) struct CloudConnection {
    pub(in crate::providers) base: String,
    pub(in crate::providers) transport: CloudGateway,
    pub(in crate::providers) auth: CloudAuthentication,
}

pub(in crate::providers) enum CloudAuthentication {
    Gateway,
    Bearer(String),
    GoogleAdc,
    ApiKey(String),
    FoundryEntra,
    AwsChain(AwsAuthConfig),
}

type Route = (CloudGatewayProtocol, CloudAuthentication);

impl CloudProvider {
    pub(in crate::providers) fn gateway(
        self,
        config: &GatewaySettings,
    ) -> Result<CloudConnection, String> {
        let [_, endpoint, bypass] = self.environment();
        let mut base = value(config, endpoint)
            .filter(|base| !base.trim().is_empty())
            .unwrap_or_default();
        let regional_endpoints = base.is_empty();
        let mut aws_region = None;
        let delegate_auth = switched_on(config, bypass);
        if matches!(self, Self::Bedrock | Self::Mantle | Self::Vertex)
            && delegate_auth
            && base.is_empty()
        {
            return Err(format!("{endpoint} is required when {bypass}=1"));
        }
        let (protocol, auth) = match self {
            Self::Bedrock | Self::Mantle => {
                let (route, region) = self.bedrock_route(config, &mut base, delegate_auth)?;
                aws_region = Some(region);
                route
            }
            Self::Vertex => vertex_route(config, &mut base, delegate_auth)?,
            Self::Foundry => {
                let (destination, resource) = foundry_destination(config)?;
                base = destination;
                (
                    CloudGatewayProtocol::Foundry { resource },
                    foundry_authentication(config, &base, delegate_auth)?,
                )
            }
            Self::ClaudeAws => {
                claude_aws_route(config, &mut base, regional_endpoints, delegate_auth)?
            }
            Self::ClaudeGoogleCloud => {
                let (destination, protocol) = claude_google_cloud_destination(config)?;
                base = destination;
                let auth = if delegate_auth {
                    CloudAuthentication::Gateway
                } else {
                    CloudAuthentication::GoogleAdc
                };
                (protocol, auth)
            }
        };
        let transport = self.transport(config, &base, protocol, aws_region, regional_endpoints)?;
        Ok(CloudConnection {
            base,
            transport,
            auth,
        })
    }

    fn bedrock_route(
        self,
        config: &GatewaySettings,
        base: &mut String,
        delegate_auth: bool,
    ) -> Result<(Route, BedrockRegion), String> {
        let [_, endpoint, bypass] = self.environment();
        let region = bedrock_region(config);
        let (protocol, service, native_endpoint) = if self == Self::Mantle {
            (
                CloudGatewayProtocol::Mantle,
                "Amazon Bedrock (Mantle)",
                mantle_endpoint(&region.name),
            )
        } else {
            (
                CloudGatewayProtocol::Bedrock,
                "Amazon Bedrock",
                bedrock_endpoint(&region.name),
            )
        };
        let auth = if delegate_auth {
            CloudAuthentication::Gateway
        } else if let Some(bearer) =
            value(config, BEDROCK_API_KEY).filter(|key| !key.trim().is_empty())
        {
            gateway_headers_authenticate("", &bearer)
                .map_err(|_| format!("Invalid {BEDROCK_API_KEY} header value"))?;
            if base.is_empty() {
                *base = native_endpoint;
            }
            CloudAuthentication::Bearer(bearer)
        } else if self == Self::Bedrock && !bedrock_also_uses_mantle(config) {
            if base.is_empty() {
                *base = native_endpoint;
            }
            CloudAuthentication::AwsChain(aws_auth_config(config, &region.name)?)
        } else {
            return Err(format!(
                "Set {BEDROCK_API_KEY} for {service} or configure {endpoint} with {bypass}=1"
            ));
        };
        Ok(((protocol, auth), region))
    }

    fn transport(
        self,
        config: &GatewaySettings,
        base: &str,
        protocol: CloudGatewayProtocol,
        aws_region: Option<BedrockRegion>,
        regional_endpoints: bool,
    ) -> Result<CloudGateway, String> {
        let mut transport = CloudGateway::new(base, protocol).map_err(|error| error.to_string())?;
        if self == Self::Bedrock
            && let Some(tier) = value(config, BEDROCK_SERVICE_TIER)
        {
            transport = transport
                .with_bedrock_service_tier(tier)
                .map_err(|error| error.to_string())?;
        }
        if let Some(region) = aws_region {
            transport = transport.with_bedrock_region(region);
            if self == Self::Bedrock && bedrock_also_uses_mantle(config) {
                transport = transport
                    .with_mantle_alongside_invoke()
                    .map_err(|error| error.to_string())?;
            }
            if regional_endpoints
                && let Some(region) = value(config, BEDROCK_SMALL_MODEL_REGION)
                    .filter(|region| valid_bedrock_region(region))
                && let Some(model) = pinned_small_model(|key| value(config, key)).or_else(|| {
                    (self == Self::Mantle)
                        .then(|| cloud_gateway_default_model(config, "haiku"))
                        .flatten()
                })
            {
                transport = transport
                    .with_bedrock_small_model_region(model, region)
                    .map_err(|error| error.to_string())?;
            }
        }
        if self == Self::Vertex {
            let regions = VERTEX_MODEL_REGIONS
                .iter()
                .filter_map(|&(model, variable)| {
                    value(config, variable)
                        .filter(|region| valid_vertex_region(region))
                        .map(|region| (model.to_owned(), region))
                })
                .collect();
            transport = transport
                .with_vertex_model_regions(regions, regional_endpoints)
                .map_err(|error| error.to_string())?;
        }
        Ok(transport)
    }
}

fn vertex_route(
    config: &GatewaySettings,
    base: &mut String,
    delegate_auth: bool,
) -> Result<Route, String> {
    let project = value(config, VERTEX_PROJECT)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("{VERTEX_PROJECT} is required for the Vertex gateway"))?;
    let region = vertex_region(config);
    let auth = if delegate_auth {
        CloudAuthentication::Gateway
    } else {
        if base.is_empty() {
            *base = vertex_endpoint(&region);
        }
        CloudAuthentication::GoogleAdc
    };
    Ok((CloudGatewayProtocol::Vertex { project, region }, auth))
}

fn claude_aws_route(
    config: &GatewaySettings,
    base: &mut String,
    regional_endpoints: bool,
    delegate_auth: bool,
) -> Result<Route, String> {
    let workspace = non_empty(config, CLAUDE_AWS_WORKSPACE)
        .ok_or_else(|| format!("{CLAUDE_AWS_WORKSPACE} is required for Claude Platform on AWS"))?;
    let workspace = workspace.trim().to_owned();
    let region = bedrock_region(config).name;
    if regional_endpoints {
        *base = claude_aws_endpoint(&region);
    }
    let auth = claude_aws_authentication(config, base, &workspace, delegate_auth)?;
    Ok((
        CloudGatewayProtocol::ClaudeAws {
            workspace,
            region,
            custom_base: !regional_endpoints,
            skip_auth: delegate_auth,
        },
        auth,
    ))
}
