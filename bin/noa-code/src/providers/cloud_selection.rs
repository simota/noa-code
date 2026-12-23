use super::cloud_gateway::{CloudProvider, cloud_gateway_default_model};
use crate::settings::{GatewaySettings, Settings};

pub(crate) fn uses_cloud_provider() -> bool {
    CloudProvider::from_process_environment().is_some()
}

pub(crate) fn has_configured_cloud_provider(value: impl FnMut(&str) -> Option<String>) -> bool {
    CloudProvider::selected(value).is_some()
}

pub(crate) fn configured_cloud_provider(settings: &Settings) -> bool {
    let config = settings.active_gateway_settings();
    CloudProvider::configured(&config).is_some()
}

pub(crate) fn configured_web_search_available(settings: &Settings) -> bool {
    let config = settings.active_gateway_settings();
    !matches!(
        CloudProvider::configured(&config),
        Some(CloudProvider::Bedrock | CloudProvider::Mantle)
    )
}

pub(crate) fn supports_mcp_channels(settings: &Settings) -> bool {
    let config = settings.active_gateway_settings();
    CloudProvider::configured(&config).is_none()
}

pub(crate) fn uses_foundry(config: &GatewaySettings) -> bool {
    CloudProvider::configured(config) == Some(CloudProvider::Foundry)
}

pub(crate) fn cloud_fast_mode_unavailable(config: &GatewaySettings) -> bool {
    matches!(
        CloudProvider::configured(config),
        Some(
            CloudProvider::Bedrock
                | CloudProvider::Mantle
                | CloudProvider::Foundry
                | CloudProvider::ClaudeAws
                | CloudProvider::ClaudeGoogleCloud
        )
    )
}

pub(crate) fn cloud_advisor_unavailable(config: &GatewaySettings) -> bool {
    matches!(
        CloudProvider::configured(config),
        Some(
            CloudProvider::Bedrock
                | CloudProvider::Mantle
                | CloudProvider::Vertex
                | CloudProvider::Foundry
        )
    )
}

pub(crate) fn web_fetch_default_model(config: &GatewaySettings) -> String {
    if CloudProvider::configured(config) == Some(CloudProvider::Vertex) {
        "claude-haiku-4-5-20251001".into()
    } else {
        cloud_gateway_default_model(config, "haiku")
            .unwrap_or_else(|| crate::settings::model_id("haiku".into()))
    }
}
