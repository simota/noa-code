use std::ffi::OsStr;

use super::claude_platform::matches_claude_aws_launch;
use super::environment::{CLAUDE_AWS_WORKSPACE, VERTEX_QUOTA_PROJECT};
use super::foundry::matches_foundry_launch;
use super::{CloudProvider, ShellGateway, non_empty, value};
use crate::providers::ANTHROPIC_CUSTOM_HEADERS;
use crate::settings::GatewaySettings;

pub(in crate::providers) fn custom_headers(
    config: &GatewaySettings,
    provider: Option<CloudProvider>,
    base: &str,
) -> String {
    if let Some(headers) = config.value(ANTHROPIC_CUSTOM_HEADERS) {
        return headers.to_owned();
    }
    if provider == Some(CloudProvider::ClaudeAws)
        && let Some(workspace) = non_empty(config, CLAUDE_AWS_WORKSPACE)
        && !matches_claude_aws_launch(base, workspace.trim())
    {
        return String::new();
    }
    if provider == Some(CloudProvider::Foundry) && !matches_foundry_launch(base) {
        return String::new();
    }
    if provider == Some(CloudProvider::ClaudeGoogleCloud)
        && CloudProvider::from_process_environment() == provider
        && !crate::providers::same_gateway_destination(config, &GatewaySettings::default())
    {
        return String::new();
    }
    if let Some(shell) = ShellGateway::capture()
        && (shell.provider != provider || provider.is_some() && shell.endpoint != OsStr::new(base))
    {
        return String::new();
    }
    std::env::var(ANTHROPIC_CUSTOM_HEADERS).unwrap_or_default()
}

pub(in crate::providers) fn configure_vertex_quota_project(
    config: &GatewaySettings,
    headers: &mut String,
) -> Result<(), String> {
    let Some(project) =
        value(config, VERTEX_QUOTA_PROJECT).filter(|project| !project.trim().is_empty())
    else {
        return Ok(());
    };
    if headers.lines().any(|line| {
        line.split_once(':')
            .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("x-goog-user-project"))
    }) {
        return Ok(());
    }
    let project = project.trim();
    reqwest::header::HeaderValue::from_str(project)
        .map_err(|_| format!("Invalid {VERTEX_QUOTA_PROJECT}"))?;
    headers.push_str("\nX-Goog-User-Project: ");
    headers.push_str(project);
    Ok(())
}
