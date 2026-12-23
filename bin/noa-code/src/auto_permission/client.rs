use noa_code_core::ModelClient;

use crate::providers::{Api, Backend};
use crate::settings::Settings;
use crate::tui::safe_text;

pub(crate) fn policy_client(
    settings: &Settings,
    backend: Backend,
    requested: Option<&str>,
    api: Option<&Api>,
) -> Result<Box<dyn ModelClient>, String> {
    let chosen = match (backend, requested) {
        (Backend::Anthropic, Some(model)) => Some(settings.session_model_id(model)),
        (Backend::Anthropic, None) => settings.model()?,
        (Backend::Openai, model) => model.map(str::to_owned),
    };
    let chosen = backend.model(chosen)?;
    let model = settings.request_model(backend, &chosen, false);
    if !settings.allows_model(&model) {
        return Err(format!(
            "Model {} is not allowed by settings.",
            safe_text(&model)
        ));
    }
    let api = match api {
        Some(api) => api.clone(),
        None => {
            let mut api = backend.api_for(Some(settings))?;
            backend.configure_request(&mut api, settings);
            api
        }
    };
    Ok(backend.hook_client(api, model.into_owned()))
}
