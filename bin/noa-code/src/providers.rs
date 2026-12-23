mod allowed_providers;
mod api;
pub(crate) mod auth;
mod backend;
mod background_gateway;
mod cloud_gateway;
mod cloud_selection;
mod gateway;
#[cfg(test)]
mod gateway_tests;
mod network;
mod request_environment;
mod sdk_connection;
mod snapshot;

use std::sync::Arc;

use clap::ValueEnum;

pub(crate) use allowed_providers::check_allowed_providers;
pub use api::Api;
pub(crate) use background_gateway::scope_background_gateway;
use cloud_gateway::CloudProvider;
pub(crate) use cloud_gateway::{
    CloudStatus, GATEWAY_ROUTE_ENV, ShellGateway, aws_profiles, aws_verification,
    bedrock_region_name, cloud_gateway_default_model, cloud_gateway_environment,
    live_cloud_environment, value as gateway_value, vertex_region,
};
pub(crate) use cloud_selection::{
    cloud_advisor_unavailable, cloud_fast_mode_unavailable, configured_cloud_provider,
    configured_web_search_available, has_configured_cloud_provider, supports_mcp_channels,
    uses_cloud_provider, uses_foundry, web_fetch_default_model,
};
use gateway::{anthropic_gateway_base, anthropic_gateway_key, profile_for_destination};
pub(crate) use gateway::{cloud_setup_api, parse_anthropic_api_key, same_gateway_destination};
pub(crate) use network::{network_environment, network_environment_values, proxy_scheme_error};
pub(crate) use request_environment::{
    extra_body_before_model_selection, read_extra_body, read_extra_body_bytes, supported_beta_flags,
};
pub(crate) use sdk_connection::{SdkConnectionInfo, SdkKeySource};
pub(crate) use snapshot::{GatewaySnapshot, aws_credential_provider};

const DEFAULT_OPENAI_MODEL: &str = "gpt-6.2-sol";
pub(crate) const ANTHROPIC_EXTRA_BODY: &str = "CLAUDE_CODE_EXTRA_BODY";
pub(crate) const ANTHROPIC_BETAS: &str = "ANTHROPIC_BETAS";
pub(crate) const ANTHROPIC_BASE_URL: &str = "ANTHROPIC_BASE_URL";
pub(crate) const ANTHROPIC_API_KEY: &str = "ANTHROPIC_API_KEY";
pub(crate) use noa_code_anthropic::AUTH_TOKEN_ENV as ANTHROPIC_AUTH_TOKEN;
pub(crate) use noa_code_anthropic::CUSTOM_HEADERS_ENV as ANTHROPIC_CUSTOM_HEADERS;
pub(crate) const NO_LLM_GATEWAY: &str = "No LLM gateway";
pub(crate) const CONTEXT_BETA: &str = "context-1m-2025-08-07";
pub(crate) type GatewaySnapshotReader =
    Arc<dyn Fn() -> Result<GatewaySnapshot, String> + Send + Sync>;

pub fn requires_explicit_model(model: &str) -> bool {
    model
        .split(|character: char| !character.is_ascii_alphanumeric())
        .any(|part| part.eq_ignore_ascii_case("astra") || part.eq_ignore_ascii_case("fable"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Backend {
    Anthropic,
    Openai,
}

pub struct SelectedModel {
    pub backend: Backend,
    pub model: String,
    pub effort: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClientCompaction {
    Off,
    Automatic(Option<u32>),
    Local(u32),
    OnOverflow,
}
