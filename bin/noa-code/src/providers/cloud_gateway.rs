mod aws;
mod claude_platform;
mod connection;
mod default_models;
mod environment;
mod foundry;
mod google;
mod headers;
mod provider;
mod shell;
mod status;
#[cfg(test)]
mod tests;

pub(crate) use aws::{aws_profiles, aws_verification, bedrock_region_name};
pub(super) use connection::CloudAuthentication;
pub(crate) use default_models::cloud_gateway_default_model;
pub(super) use environment::{CLAUDE_AWS_WORKSPACE, CLAUDE_GOOGLE_CLOUD_WORKSPACE};
pub(crate) use environment::{
    GATEWAY_ROUTE_ENV, cloud_gateway_environment, live_cloud_environment,
};
pub(super) use google::google_adc_command;
pub(crate) use google::vertex_region;
pub(super) use headers::{configure_vertex_quota_project, custom_headers};
pub(super) use provider::CloudProvider;
pub(crate) use shell::ShellGateway;
pub(crate) use status::CloudStatus;

use crate::settings::{GatewaySettings, enabled_switch};

pub(crate) fn value(config: &GatewaySettings, key: &str) -> Option<String> {
    config
        .value(key)
        .map(str::to_owned)
        .or_else(|| std::env::var(key).ok())
}

fn non_empty(config: &GatewaySettings, key: &str) -> Option<String> {
    value(config, key).filter(|value| !value.trim().is_empty())
}

fn switched_on(config: &GatewaySettings, key: &str) -> bool {
    value(config, key).as_deref().is_some_and(enabled_switch)
}

fn inherited_credential(config: &GatewaySettings, key: &str, inherit: bool) -> Option<String> {
    config
        .value(key)
        .map(str::to_owned)
        .or_else(|| inherit.then(|| std::env::var(key).ok()).flatten())
        .filter(|value| !value.trim().is_empty())
}

pub(super) fn display_endpoint(endpoint: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(endpoint).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}
