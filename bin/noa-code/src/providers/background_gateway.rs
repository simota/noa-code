use std::path::Path;

use super::cloud_gateway::{self, CloudProvider};
use super::{
    ANTHROPIC_API_KEY, ANTHROPIC_AUTH_TOKEN, ANTHROPIC_BASE_URL, ANTHROPIC_CUSTOM_HEADERS,
    NO_LLM_GATEWAY,
};
use crate::settings::GatewaySettings;

const BACKGROUND_GATEWAY_DIRECTORY: &str = "NOA_BACKGROUND_GATEWAY_DIRECTORY";

const BACKGROUND_GATEWAY_SUPERVISOR_MISMATCH: &str = "NOA_BACKGROUND_GATEWAY_SUPERVISOR_MISMATCH";

pub(crate) fn scope_background_gateway(
    command: &mut std::process::Command,
    destination: &Path,
    supervisor_mismatch: bool,
) {
    for name in [
        ANTHROPIC_BASE_URL,
        ANTHROPIC_API_KEY,
        ANTHROPIC_AUTH_TOKEN,
        ANTHROPIC_CUSTOM_HEADERS,
    ] {
        command.env_remove(name);
    }
    command.env(BACKGROUND_GATEWAY_DIRECTORY, destination);
    if supervisor_mismatch {
        command.env(BACKGROUND_GATEWAY_SUPERVISOR_MISMATCH, "1");
    }
}

pub(super) fn unavailable_background_gateway(config: &GatewaySettings) -> Option<String> {
    let directory = std::env::var_os(BACKGROUND_GATEWAY_DIRECTORY)?;
    let provider = CloudProvider::configured(config);
    let base = provider.map_or_else(
        || cloud_gateway::value(config, ANTHROPIC_BASE_URL),
        |provider| {
            if provider == CloudProvider::ClaudeGoogleCloud {
                cloud_gateway::value(config, provider.base())
            } else {
                provider.destination(config)
            }
        },
    );
    if base.is_some_and(|base| !base.trim().is_empty()) {
        return None;
    }
    let directory = crate::tui::safe_text(&directory.to_string_lossy());
    if std::env::var_os(BACKGROUND_GATEWAY_SUPERVISOR_MISMATCH).is_some() {
        return Some(format!(
            "{NO_LLM_GATEWAY}. Restart the supervisor with noa-code daemon stop --any --keep-workers, then run noa-code respawn from {directory} with the gateway exported. You can also configure the gateway in settings"
        ));
    }
    Some(format!(
        "{NO_LLM_GATEWAY}. Run noa-code respawn for this session from {directory} with the gateway exported, or configure the gateway in settings"
    ))
}
