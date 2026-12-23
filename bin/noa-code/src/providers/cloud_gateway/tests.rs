mod aws;
mod claude_platform;
mod foundry;
mod vertex;

use noa_code_anthropic::{BedrockRegion, BedrockRegionSource};
use serde_json::json;

use super::claude_platform::{claude_google_cloud_destination, claude_google_cloud_endpoint};
use super::environment::{
    BEDROCK_API_KEY, BEDROCK_SERVICE_TIER, CLAUDE_AWS, CLAUDE_AWS_API_KEY, FOUNDRY_API_KEY,
    FOUNDRY_RESOURCE, GOOGLE_ADC_COMMAND,
};
use super::*;
use crate::providers::GatewaySnapshot;
use crate::providers::gateway::resolve_anthropic_gateway;

fn settings(environment: serde_json::Value) -> GatewaySettings {
    let mut config = GatewaySettings::default();
    config.merge(json!({"env":environment}).as_object().unwrap(), false, true);
    config
}
