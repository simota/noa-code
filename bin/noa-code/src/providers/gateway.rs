use std::path::Path;
use std::sync::{Arc, Mutex};

use noa_code_anthropic::{ModelAvailability, gateway_headers_authenticate};

use super::cloud_gateway::{self, CloudAuthentication, CloudProvider};
use super::{
    ANTHROPIC_API_KEY, ANTHROPIC_AUTH_TOKEN, ANTHROPIC_BASE_URL, Api, GatewaySnapshot,
    GatewaySnapshotReader, SdkKeySource, aws_credential_provider, network_environment_values,
};
use crate::api_key_helper::{ApiKeyHelper, DEFAULT_TTL_MS, TTL_ENV, profile::Profile};
use crate::settings::{GatewaySettings, Settings, provider_managed_by_host};

pub(crate) fn parse_anthropic_api_key(value: &str) -> Result<Option<String>, String> {
    if let Some((index, _)) = value
        .chars()
        .enumerate()
        .find(|(_, character)| *character < ' ' || *character == '\u{7f}' || *character > '\u{ff}')
    {
        return Err(format!(
            "Invalid {ANTHROPIC_API_KEY}: invalid header character at position {}",
            index + 1
        ));
    }
    let key = value.trim();
    Ok((!key.is_empty()).then(|| key.to_owned()))
}

pub(super) fn is_first_party_api(base: &str) -> bool {
    reqwest::Url::parse(base).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str() == Some("api.anthropic.com")
            && url.port().is_none()
    })
}

fn launch_gateway_base() -> String {
    std::env::var(ANTHROPIC_BASE_URL)
        .unwrap_or_else(|_| noa_code_anthropic::DEFAULT_BASE_URL.into())
}

pub(crate) fn same_gateway_destination(current: &GatewaySettings, old: &GatewaySettings) -> bool {
    let destination = |config: &GatewaySettings| {
        let provider = CloudProvider::configured(config);
        let base = provider.map_or_else(
            || anthropic_gateway_base(config),
            |provider| provider.destination(config).unwrap_or_default(),
        );
        let workspace = match provider {
            Some(CloudProvider::ClaudeAws) => {
                cloud_gateway::value(config, cloud_gateway::CLAUDE_AWS_WORKSPACE)
            }
            Some(CloudProvider::ClaudeGoogleCloud) => {
                cloud_gateway::value(config, cloud_gateway::CLAUDE_GOOGLE_CLOUD_WORKSPACE)
            }
            _ => None,
        };
        (provider, base, workspace)
    };
    destination(current) == destination(old)
}

pub(super) enum GatewayKeyError {
    Invalid(String),
    Unavailable(String),
}

pub(super) fn anthropic_gateway_key(
    config: &GatewaySettings,
    has_helper: bool,
    bare: bool,
) -> Result<String, GatewayKeyError> {
    let override_key = config
        .value(ANTHROPIC_API_KEY)
        .map(str::to_owned)
        .or_else(|| {
            (bare || has_helper || provider_managed_by_host())
                .then(|| std::env::var(ANTHROPIC_API_KEY).unwrap_or_default())
        });
    match override_key {
        Some(key) => parse_anthropic_api_key(&key)
            .map_err(GatewayKeyError::Invalid)?
            .ok_or_else(|| GatewayKeyError::Unavailable(if bare {
                "Bare mode requires ANTHROPIC_API_KEY, ANTHROPIC_AUTH_TOKEN, apiKeyHelper in --settings, or an authentication header in ANTHROPIC_CUSTOM_HEADERS".into()
            } else {
                format!("No {ANTHROPIC_API_KEY} is configured")
            })),
        None => crate::credentials::api_key(ANTHROPIC_API_KEY).map_err(GatewayKeyError::Unavailable),
    }
}

pub(super) fn anthropic_gateway_base(config: &GatewaySettings) -> String {
    config
        .value(ANTHROPIC_BASE_URL)
        .map_or_else(launch_gateway_base, str::to_owned)
}

pub(super) fn profile_for_destination(base: &str, bare: bool) -> Result<Option<Profile>, String> {
    if bare || provider_managed_by_host() {
        return Ok(None);
    }
    let profile = Profile::read()?;
    if base.trim_end_matches('/') != noa_code_anthropic::DEFAULT_BASE_URL {
        return match profile {
            Some(Profile::Federation(_)) => {
                Err("Workload Identity Federation requires the direct Claude API endpoint".into())
            }
            Some(Profile::Console { .. }) => {
                Err("Claude Console profiles require the direct Claude API endpoint".into())
            }
            None => Ok(None),
        };
    }
    if matches!(
        profile,
        None | Some(Profile::Console {
            explicit: false,
            ..
        })
    ) && let Some(directory) = crate::console_login::signed_in_directory()
    {
        return Ok(Some(Profile::Console {
            directory,
            name: None,
            explicit: false,
        }));
    }
    Ok(profile)
}

pub(super) fn resolve_anthropic_gateway(
    config: &GatewaySettings,
    helper: Option<Arc<ApiKeyHelper>>,
    bare: bool,
) -> Result<GatewaySnapshot, String> {
    let value = |name| cloud_gateway::value(config, name).unwrap_or_default();
    if let Some(provider) = CloudProvider::configured(config) {
        return resolve_cloud_gateway(provider, config);
    }
    let key = anthropic_gateway_key(config, helper.is_some(), bare);
    let mut snapshot = GatewaySnapshot {
        key: String::new(),
        key_source: SdkKeySource::configured(
            key.as_ref().is_ok_and(|key| !key.is_empty()),
            helper.is_some(),
        ),
        base: anthropic_gateway_base(config),
        cloud_gateway: None,
        custom_headers: cloud_gateway::custom_headers(
            config,
            None,
            &anthropic_gateway_base(config),
        ),
        auth_token: value(ANTHROPIC_AUTH_TOKEN),
        helper: None,
        aws_credentials: None,
        model_availability: ModelAvailability::default(),
    };
    match key {
        Ok(key) => snapshot.key = key,
        Err(GatewayKeyError::Invalid(error)) => return Err(error),
        Err(GatewayKeyError::Unavailable(error))
            if !gateway_headers_authenticate(&snapshot.custom_headers, &snapshot.auth_token)
                .map_err(|error| error.to_string())? =>
        {
            snapshot.helper = Some(match helper {
                Some(helper) => helper,
                None => profile_for_destination(&snapshot.base, bare)?
                    .map(Profile::helper)
                    .ok_or(error)?,
            });
        }
        Err(_) => {}
    }
    Ok(snapshot)
}

fn resolve_cloud_gateway(
    provider: CloudProvider,
    config: &GatewaySettings,
) -> Result<GatewaySnapshot, String> {
    let gateway = provider.gateway(config)?;
    let mut custom_headers = cloud_gateway::custom_headers(config, Some(provider), &gateway.base);
    let mut aws_credentials = None;
    let (key, auth_token, helper) = match gateway.auth {
        CloudAuthentication::Gateway => (String::new(), String::new(), None),
        CloudAuthentication::AwsChain(config) => {
            aws_credentials = Some(aws_credential_provider(config));
            (String::new(), String::new(), None)
        }
        CloudAuthentication::Bearer(token) => (String::new(), token, None),
        CloudAuthentication::ApiKey(key) => (key, String::new(), None),
        CloudAuthentication::FoundryEntra => (
            String::new(),
            String::new(),
            Some(Arc::new(ApiKeyHelper::foundry_entra())),
        ),
        CloudAuthentication::GoogleAdc => {
            if provider == CloudProvider::Vertex {
                cloud_gateway::configure_vertex_quota_project(config, &mut custom_headers)?;
            }
            let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
            let mut helper = ApiKeyHelper::new(
                cloud_gateway::google_adc_command(config),
                &cwd,
                DEFAULT_TTL_MS,
            );
            if provider == CloudProvider::Vertex {
                helper = helper.with_gcp_auth_refresh(config.gcp_auth_refresh.clone());
            }
            (String::new(), String::new(), Some(Arc::new(helper)))
        }
    };
    Ok(GatewaySnapshot {
        key,
        key_source: SdkKeySource::None,
        custom_headers,
        base: gateway.base,
        cloud_gateway: Some(gateway.transport),
        auth_token,
        helper,
        aws_credentials,
        model_availability: ModelAvailability::default(),
    })
}

pub(crate) fn cloud_setup_api(
    settings: &Settings,
    config: &GatewaySettings,
) -> Result<Api, String> {
    let mut api = Api::new(String::new(), String::new());
    api.network_environment = network_environment_values(Some(settings));
    api.apply_gateway(resolve_anthropic_gateway(config, None, settings.bare())?);
    Ok(api)
}

pub(super) fn live_gateway(
    settings: &Settings,
    config: GatewaySettings,
    snapshot: GatewaySnapshot,
) -> Option<GatewaySnapshotReader> {
    let read = settings.gateway_settings_source()?;
    let cwd = settings.gateway_directory.clone();
    let bare = settings.bare();
    let state = Mutex::new((config, snapshot));
    Some(Arc::new(move || {
        let mut state = state.lock().expect("Anthropic gateway configuration");
        if let Ok(mut config) = read() {
            config.inherit_environment(&state.0);
            if config != state.0 {
                let same_destination = same_gateway_destination(&config, &state.0);
                let helper = resolve_helper(&config, &cwd, same_destination.then_some(&state.1));
                let snapshot = resolve_anthropic_gateway(&config, helper, bare)?;
                *state = (config, snapshot);
            }
        }
        Ok(state.1.clone())
    }))
}

fn resolve_helper(
    config: &GatewaySettings,
    cwd: &Path,
    previous: Option<&GatewaySnapshot>,
) -> Option<Arc<ApiKeyHelper>> {
    let command = config.helper.as_deref()?;
    let ttl = config
        .value(TTL_ENV)
        .map(str::to_owned)
        .or_else(|| std::env::var(TTL_ENV).ok())
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(DEFAULT_TTL_MS);
    let helper = previous
        .and_then(|snapshot| snapshot.helper.as_ref())
        .filter(|helper| helper.matches(command, cwd, ttl))
        .cloned()
        .unwrap_or_else(|| Arc::new(ApiKeyHelper::new(command.into(), cwd, ttl)));
    Some(helper)
}
