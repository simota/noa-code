use std::path::Path;

use noa_code_agent::SessionConfig;

use crate::providers::{Api, Backend};
use crate::{
    background_sessions, custom_headers_helper, model_controls, peer_messaging, print_input,
    providers, settings, tui, usage_view,
};

pub(crate) fn session_model_status(
    controls: &model_controls::Controls<'_>,
    provider: Backend,
    config: &SessionConfig,
) -> (String, Option<noa_code_anthropic::FastModeCooldown>) {
    let mut model = format!("{} / {}", provider.name(), config.model);
    if let Some(agent) = &config.agent {
        model.push_str(" @");
        model.push_str(&tui::safe_text(&agent.name));
    }
    (model, controls.fast_indicator(provider, &config.model))
}

pub(crate) fn cloud_status_report(
    cloud: Option<providers::CloudStatus>,
    provider: Backend,
    model: &str,
) -> String {
    cloud.map_or_else(
        || {
            format!(
                "API provider  {}\nModel  {}",
                provider.name(),
                tui::safe_text(model)
            )
        },
        |status| status.report(),
    )
}

pub(crate) fn custom_headers_row(
    helper: Option<&custom_headers_helper::CustomHeadersHelper>,
) -> String {
    helper
        .and_then(custom_headers_helper::CustomHeadersHelper::last_error)
        .map_or_else(String::new, |error| {
            format!("\nCustom headers  {}", tui::safe_text(&error))
        })
}

pub(crate) fn peer_address_row(peers: Option<&peer_messaging::Session>) -> String {
    peers.map_or_else(String::new, |session| {
        format!(
            "Peer address  {}\n",
            tui::safe_text(&session.socket_status())
        )
    })
}

pub(crate) fn attached_session_status(
    request: &serde_json::Value,
    (provider, model): (Backend, &str),
    controls: &model_controls::Controls<'_>,
    api: Option<&Api>,
    background_input: Option<&Path>,
    peers: Option<&peer_messaging::Session>,
) -> Option<print_input::SessionResponse> {
    (request["subtype"] == background_sessions::SESSION_STATUS).then(|| {
        let model = controls.settings.request_model(
            provider,
            model,
            controls.settings.permissions.planning(),
        );
        let cloud = match api {
            Some(api) => api.connection_status(&model),
            None => provider.configured_connection_status(controls.settings, &model),
        };
        let report = background_input
            .map(background_sessions::has_attachment)
            .transpose()
            .map_err(|error| format!("Cannot check the session attachment: {error}"))
            .map(|attached| {
                let kind = match attached {
                    Some(true) => "background job · attached",
                    Some(false) => "background job · unattended",
                    None => "interactive",
                };
                let peer = peer_address_row(peers);
                serde_json::json!({
                    "report": format!(
                        "Session status\nVersion  {}\nSession kind  {kind}\n{peer}{}",
                        env!("CARGO_PKG_VERSION"),
                        cloud_status_report(cloud, provider, &model)
                    )
                })
            });
        print_input::SessionResponse::Context(report)
    })
}

pub(crate) fn status_metadata(
    controls: &model_controls::Controls<'_>,
    (provider, config): (Backend, &SessionConfig),
    directories: &settings::DirectorySettings,
    (project_dir, output_style): (&Path, String),
    pricing: usage_view::Pricing,
    api: &Api,
) -> tui::StatusMetadata {
    tui::StatusMetadata {
        model: controls.context_window(provider, &config.model),
        project_dir: project_dir.to_owned(),
        session_id: directories.current_session_id().unwrap_or_default(),
        generation: directories.hook_session_generation(),
        prompt_id: directories.last_user_prompt_id(),
        provider: provider.name().into(),
        effort: config.effort.clone(),
        fast: controls.fast_mode_for(provider, &config.model),
        thinking: controls.thinking().enabled(),
        agent: config.agent.as_ref().map(|agent| agent.name.clone()),
        pricing,
        added_dirs: controls.settings.permissions.additional_directories(),
        output_style,
        cache_ttl: controls.settings.prompt_cache_ttl(),
        rate_limits: api.rate_limits.clone(),
    }
}
