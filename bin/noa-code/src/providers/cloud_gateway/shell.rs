use std::ffi::{OsStr, OsString};
use std::process::Command;

use noa_code_anthropic::{bedrock_endpoint, mantle_endpoint, vertex_endpoint};

use super::aws::bedrock_region;
use super::claude_platform::{
    claude_aws_endpoint, claude_google_cloud_endpoint, claude_google_cloud_location,
    claude_google_cloud_project,
};
use super::environment::{
    CLAUDE_AWS_API_KEY, CLAUDE_GOOGLE_CLOUD_WORKSPACE, FOUNDRY_API_KEY, FOUNDRY_AUTH_TOKEN,
};
use super::foundry::is_native_foundry_endpoint;
use super::google::vertex_region;
use super::{CloudProvider, non_empty};
use crate::providers::{ANTHROPIC_API_KEY, ANTHROPIC_AUTH_TOKEN, ANTHROPIC_BASE_URL};
use crate::settings::{GatewaySettings, enabled_switch};

pub(crate) struct ShellGateway {
    pub(super) provider: Option<CloudProvider>,
    pub(super) endpoint: OsString,
}

impl ShellGateway {
    pub(crate) fn capture() -> Option<Self> {
        let provider = CloudProvider::from_process_environment();
        let endpoint = std::env::var_os(provider.map_or(ANTHROPIC_BASE_URL, CloudProvider::base))
            .filter(|endpoint| !endpoint.is_empty())
            .or_else(|| {
                if provider == Some(CloudProvider::ClaudeGoogleCloud)
                    && shell_delegates_auth(CloudProvider::ClaudeGoogleCloud)
                {
                    return CloudProvider::ClaudeGoogleCloud
                        .destination(&GatewaySettings::default())
                        .map(OsString::from);
                }
                (provider == Some(CloudProvider::ClaudeAws)
                    && shell_delegates_auth(CloudProvider::ClaudeAws))
                .then(|| {
                    OsString::from(claude_aws_endpoint(
                        &bedrock_region(&GatewaySettings::default()).name,
                    ))
                })
            })?;
        if is_native_shell_endpoint(provider, &endpoint) {
            return None;
        }
        Some(Self { provider, endpoint })
    }

    pub(crate) fn identity(&self) -> Option<OsString> {
        self.endpoint.to_str()?;
        let Some(provider) = self.provider else {
            return Some(self.endpoint.clone());
        };
        if !matches!(
            provider,
            CloudProvider::Foundry
                | CloudProvider::Mantle
                | CloudProvider::ClaudeAws
                | CloudProvider::ClaudeGoogleCloud
        ) && !shell_delegates_auth(provider)
        {
            return None;
        }
        let endpoint = provider.base();
        let mut identity = OsString::from(format!("{endpoint}\0"));
        identity.push(&self.endpoint);
        if provider == CloudProvider::ClaudeGoogleCloud {
            identity.push(if shell_delegates_auth(provider) {
                "\0delegated"
            } else {
                "\0adc"
            });
        }
        Some(identity)
    }

    pub(crate) fn configure_supervisor(&self, command: &mut Command) {
        if self.identity().is_some() {
            if let Some(provider) = self.provider {
                let [selection, endpoint, bypass] = provider.environment();
                command.env(selection, "1").env(endpoint, &self.endpoint);
                if provider != CloudProvider::ClaudeGoogleCloud || shell_delegates_auth(provider) {
                    command.env(bypass, "1");
                }
            } else {
                command.env(ANTHROPIC_BASE_URL, &self.endpoint);
            }
        }
    }

    pub(crate) fn scope_cloud_environment(
        gateway: Option<&Self>,
        matches: bool,
        command: &mut Command,
    ) {
        let selected = gateway
            .filter(|_| matches)
            .and_then(|gateway| gateway.provider);
        let shell_provider = CloudProvider::from_process_environment();
        for provider in CloudProvider::ALL {
            if selected != Some(provider) {
                let [_, endpoint, bypass] = provider.environment();
                let native = shell_provider == Some(provider)
                    && std::env::var_os(endpoint)
                        .is_some_and(|value| is_native_shell_endpoint(Some(provider), &value));
                if !native {
                    command.env_remove(endpoint);
                    if provider == CloudProvider::Foundry
                        && std::env::var_os(endpoint).is_some_and(|value| !value.is_empty())
                    {
                        command
                            .env_remove(FOUNDRY_API_KEY)
                            .env_remove(FOUNDRY_AUTH_TOKEN);
                    }
                    if provider == CloudProvider::ClaudeAws
                        && std::env::var_os(endpoint).is_some_and(|value| !value.is_empty())
                    {
                        command.env_remove(CLAUDE_AWS_API_KEY);
                    }
                }
                command.env_remove(bypass);
            }
        }
        if shell_provider.is_some() {
            for key in [ANTHROPIC_BASE_URL, ANTHROPIC_API_KEY] {
                command.env_remove(key);
            }
            if selected != Some(CloudProvider::ClaudeAws) {
                command.env_remove(ANTHROPIC_AUTH_TOKEN);
            }
        }
    }
}

fn is_native_shell_endpoint(provider: Option<CloudProvider>, endpoint: &OsStr) -> bool {
    let Some(endpoint) = endpoint.to_str() else {
        return false;
    };
    let launcher = GatewaySettings::default();
    let native = match provider {
        None => noa_code_anthropic::DEFAULT_BASE_URL.to_owned(),
        Some(CloudProvider::Bedrock) => bedrock_endpoint(&bedrock_region(&launcher).name),
        Some(CloudProvider::Mantle) => mantle_endpoint(&bedrock_region(&launcher).name),
        Some(CloudProvider::ClaudeAws) => claude_aws_endpoint(&bedrock_region(&launcher).name),
        Some(CloudProvider::Vertex) => vertex_endpoint(&vertex_region(&launcher)),
        Some(CloudProvider::ClaudeGoogleCloud) => {
            let (Some(project), Some(workspace)) = (
                claude_google_cloud_project(&launcher),
                non_empty(&launcher, CLAUDE_GOOGLE_CLOUD_WORKSPACE),
            ) else {
                return false;
            };
            let location = claude_google_cloud_location(&launcher);
            let Ok(base) = claude_google_cloud_endpoint(&project, &location, &workspace) else {
                return false;
            };
            base
        }
        Some(CloudProvider::Foundry) => {
            return is_native_foundry_endpoint(endpoint)
                && !shell_delegates_auth(CloudProvider::Foundry);
        }
    };
    endpoint.trim_end_matches('/') == native && !provider.is_some_and(shell_delegates_auth)
}

fn shell_delegates_auth(provider: CloudProvider) -> bool {
    std::env::var(provider.environment()[2])
        .as_deref()
        .is_ok_and(enabled_switch)
}
