use super::cloud_gateway::{self, CloudProvider};
use super::gateway::is_first_party_api;
use super::{ANTHROPIC_BASE_URL, Backend};
use crate::settings::{Settings, enabled_switch};

const PROVIDER_NAMES: [&str; 9] = [
    "anthropic",
    "bedrock",
    "vertex",
    "foundry",
    "anthropicAws",
    "anthropicGoogleCloud",
    "mantle",
    "customEndpoint",
    "gateway",
];

struct SessionProvider {
    name: &'static str,
    selected_by: String,
    pin: Option<(&'static str, String)>,
}

fn session_providers(
    backend: Backend,
    mut value: impl FnMut(&str) -> Option<String>,
) -> Result<Vec<SessionProvider>, String> {
    if backend == Backend::Openai {
        return Err("The OpenAI provider (--provider openai) is not one of the providers managed allowedProviders can admit".into());
    }
    let configured = |value: &mut dyn FnMut(&str) -> Option<String>, key: &str| {
        value(key).filter(|value| !value.trim().is_empty())
    };
    let mut providers = Vec::new();
    match CloudProvider::selected(&mut value) {
        Some(provider) => {
            let switch = provider.environment()[0];
            providers.push(SessionProvider {
                name: provider.auth_id(),
                selected_by: switch.into(),
                pin: None,
            });
            if provider == CloudProvider::Bedrock
                && configured(&mut value, CloudProvider::Mantle.environment()[0])
                    .as_deref()
                    .is_some_and(enabled_switch)
            {
                providers.push(SessionProvider {
                    name: "mantle",
                    selected_by: CloudProvider::Mantle.environment()[0].into(),
                    pin: None,
                });
            }
            if let Some(endpoint) = configured(&mut value, provider.base()) {
                providers.push(SessionProvider {
                    name: "customEndpoint",
                    selected_by: provider.base().into(),
                    pin: Some((provider.base(), endpoint)),
                });
            }
        }
        None => {
            let base = configured(&mut value, ANTHROPIC_BASE_URL);
            match base.filter(|base| !is_first_party_api(base)) {
                Some(base) => providers.push(SessionProvider {
                    name: "customEndpoint",
                    selected_by: ANTHROPIC_BASE_URL.into(),
                    pin: Some((ANTHROPIC_BASE_URL, base)),
                }),
                None => providers.push(SessionProvider {
                    name: "anthropic",
                    selected_by: "the default Anthropic API".into(),
                    pin: None,
                }),
            }
        }
    }
    Ok(providers)
}

pub(crate) fn check_allowed_providers(backend: Backend, settings: &Settings) -> Result<(), String> {
    let Some(entries) = settings.managed_plugins.allowed_providers() else {
        return Ok(());
    };
    let (allowed, unknown): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|entry| PROVIDER_NAMES.contains(&entry.as_str()));
    for entry in &unknown {
        eprintln!("noa-code: Ignoring unrecognized provider {entry:?} in managed allowedProviders");
    }
    if allowed.is_empty() {
        return Err("Managed allowedProviders admits no provider, so noa-code cannot start on this machine. Ask your administrator to list a provider.".into());
    }
    let config = settings.gateway_settings();
    let providers =
        session_providers(backend, |key| cloud_gateway::value(&config, key)).map_err(|reason| {
            format!(
                "{reason}. Managed allowedProviders allows: {}.",
                allowed.join(", ")
            )
        })?;
    for provider in providers {
        if !allowed.iter().any(|entry| entry == provider.name) {
            return Err(format!(
                "Provider {:?}, selected by {}, is not in managed allowedProviders ({}). Unset {} or choose an allowed provider to continue.",
                provider.name,
                provider.selected_by,
                allowed.join(", "),
                provider.selected_by,
            ));
        }
        if let Some((variable, endpoint)) = provider.pin
            && settings
                .managed_plugins
                .managed_environment(variable)
                .as_deref()
                != Some(endpoint.as_str())
        {
            return Err(format!(
                "{variable} is not the endpoint pinned in the managed env block, so managed allowedProviders refuses \"customEndpoint\". Use the pinned value or unset {variable} to continue."
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
