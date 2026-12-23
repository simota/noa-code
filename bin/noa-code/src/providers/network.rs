use std::collections::BTreeMap;

use crate::settings::Settings;

const NETWORK_ENVIRONMENT: &[&str] = &[
    "API_TIMEOUT_MS",
    "API_FORCE_IDLE_TIMEOUT",
    "CLAUDE_ENABLE_BYTE_WATCHDOG",
    "CLAUDE_ENABLE_BYTE_WATCHDOG_BEDROCK",
    "CLAUDE_ENABLE_STREAM_WATCHDOG",
    "CLAUDE_STREAM_IDLE_TIMEOUT_MS",
    "CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS",
    "CLAUDE_STREAM_FIRST_BYTE_TIMEOUT_MS",
    noa_code_anthropic::DISABLE_STREAM_DAMAGE_CHECK,
    noa_code_anthropic::GATEWAY_HINT_HEADERS,
    noa_code_anthropic::DISABLE_NONSTREAMING_FALLBACK,
    noa_code_anthropic::ALWAYS_ENABLE_EFFORT,
    noa_code_anthropic::DISABLE_BEDROCK_CONTENT_TYPE_DEFAULT,
    noa_code_anthropic::DISABLE_BEDROCK_CONTENT_TYPE_GUARD,
    noa_code_anthropic::DISABLE_REPLAYED_THINKING_PROBE,
    noa_code_anthropic::FINE_GRAINED_TOOL_STREAMING,
    noa_code_anthropic::DISABLE_INTERLEAVED_THINKING,
    "CLAUDE_ASYNC_AGENT_STALL_TIMEOUT_MS",
    noa_code_anthropic::NONSTREAMING_TIMEOUT_RETRIES,
    "CLAUDE_CODE_CLIENT_CERT",
    crate::custom_headers_helper::TTL_ENV,
    "CLAUDE_CODE_CLIENT_KEY",
    "CLAUDE_CODE_CLIENT_KEY_PASSPHRASE",
    "CLAUDE_CODE_DISABLE_MTLS_RELOAD_ON_STALE_CONNECTION",
    noa_code_anthropic::GZIP_REQUEST_BODIES,
    noa_code_agent::MAX_RETRIES_ENV,
    noa_code_agent::OVERLOADED_BASE_DELAY_ENV,
    noa_code_agent::OVERLOADED_MAX_DELAY_ENV,
    noa_code_agent::RETRY_WATCHDOG_ENV,
    noa_code_agent::RETRY_WATCHDOG_MAX_WAIT_ENV,
];

pub(super) const DISABLE_PROXY_SCHEME_REPAIR: &str = "CLAUDE_CODE_DISABLE_PROXY_SCHEME_REPAIR";

const PERSONAL_NETWORK_ENVIRONMENT: &[&str] = &[
    DISABLE_PROXY_SCHEME_REPAIR,
    noa_code_anthropic::CERT_STORE,
    noa_code_anthropic::DISABLE_RESPONSE_COMPRESSION,
];

pub(crate) fn proxy_scheme_error(
    lookup: impl Fn(&str) -> Option<String>,
    terminal: bool,
) -> Option<String> {
    let repair_disabled = lookup(DISABLE_PROXY_SCHEME_REPAIR)
        .as_deref()
        .and_then(noa_code_core::env::switch)
        .unwrap_or(false);
    if !terminal && !repair_disabled {
        return None;
    }
    let (name, value) = ["HTTPS_PROXY", "https_proxy"]
        .into_iter()
        .find_map(|name| Some((name, lookup(name)?)))?;
    let value = value.trim();
    (!value.is_empty() && !value.contains("://")).then(|| {
        format!(
            "{name} is set to a plain host:port. Write it as a complete URL, such as http://{}",
            crate::tui::safe_text(value)
        )
    })
}

pub(crate) fn network_environment(key: &str, repo_settings: bool) -> bool {
    NETWORK_ENVIRONMENT.contains(&key)
        || !repo_settings && PERSONAL_NETWORK_ENVIRONMENT.contains(&key)
}

pub(crate) fn network_environment_values(settings: Option<&Settings>) -> BTreeMap<String, String> {
    let configured = NETWORK_ENVIRONMENT
        .iter()
        .chain(PERSONAL_NETWORK_ENVIRONMENT)
        .filter_map(|name| {
            let value = match settings {
                Some(settings) => settings.model_environment(name),
                None => std::env::var(name).ok(),
            }?;
            Some(((*name).to_owned(), value))
        });
    let transport = noa_code_anthropic::PROXY_VARIABLES
        .iter()
        .chain([&noa_code_anthropic::NODE_EXTRA_CA_CERTS])
        .filter_map(|name| {
            let value = match settings {
                Some(settings) => settings.monitor_network_environment(name),
                None => std::env::var(name).ok(),
            }?;
            Some(((*name).to_owned(), value))
        });
    configured.chain(transport).collect()
}
