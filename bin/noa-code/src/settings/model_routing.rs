use std::borrow::Cow;
use std::path::Path;
use std::sync::{Arc, RwLock};

use noa_code_agent::FallbackChain;
use noa_code_anthropic::strip_extended_context_suffix;
use serde_json::Value;

use crate::providers::{Backend, requires_explicit_model};

use super::context_window::ContextCapability;
use super::environment::enabled_switch;
use super::model_catalog::{canonical_id, is_opus_plan, pinned_small_model};
use super::{DISABLE_REFUSAL_FALLBACK, SWITCH_MODELS_ON_FLAG, Settings};

impl Settings {
    pub(crate) fn configure_model_hooks(
        &self,
        backend: Backend,
        api: Option<crate::providers::Api>,
        spend: crate::usage_view::Spend,
        (cwd, selection): (&Path, &crate::tool_selection::Selection),
        session: Arc<RwLock<(String, String)>>,
    ) {
        let models = Self {
            layers: self.layers.clone(),
            permissions: self.permissions.clone(),
            model_policy: self.model_policy.clone(),
            model_overrides: self.model_overrides.clone(),
            model_environment_sources: self.model_environment_sources.clone(),
            workspace_model_layers: self.workspace_model_layers.clone(),
            api_key_helpers: self.api_key_helpers.clone(),
            custom_headers_helper: self.custom_headers_helper.clone(),
            gateway_directory: self.gateway_directory.clone(),
            mode: self.mode,
            trusted_workspace_gateway: self.trusted_workspace_gateway,
            trusted_workspace_hooks: self.trusted_workspace_hooks,
            personal_layer: self.personal_layer,
            carried_extra_body: self.carried_extra_body.clone(),
            flag_betas: self.flag_betas.clone(),
            ..Default::default()
        };
        self.directories.configure_model_hooks(
            Arc::new(move |requested, prompt_cache| {
                let model = models.hook_model(
                    backend,
                    requested,
                    &session.read().expect("session model selection").0,
                )?;
                let api = match &api {
                    Some(api) => api.clone(),
                    None => {
                        let mut api = backend.api_for(Some(&models))?;
                        backend.configure_request(&mut api, &models);
                        api
                    }
                };
                let client = backend.hook_client_with_cache(api, model.clone(), prompt_cache);
                Ok((model, client))
            }),
            spend,
            crate::configured_hooks::ModelHookWorkspace {
                root: cwd.to_owned(),
                rules: self.permissions.clone(),
                selection: selection.clone(),
            },
        );
    }

    pub(crate) fn trusts_project_workflows(&self) -> bool {
        self.trusted_workspace_hooks
    }

    pub(crate) fn allows_session_goal(&self) -> bool {
        self.trusted_workspace_hooks
            && !self.directories.hooks_disabled()
            && !self.managed_plugins.only_managed_hooks()
    }

    pub(crate) fn hook_model(
        &self,
        backend: Backend,
        requested: Option<&str>,
        session: &str,
    ) -> Result<String, String> {
        if backend != Backend::Anthropic {
            return backend.model(requested.map(str::to_owned));
        }
        let model = if let Some(requested) = requested {
            self.main_model_id(requested)
        } else if let Some(model) = pinned_small_model(|key| self.model_environment(key)) {
            model
        } else if crate::providers::uses_foundry(&self.active_gateway_settings()) {
            return self.background_session_model(session);
        } else {
            self.main_model_id("haiku")
        };
        if self.denies_model(&model) {
            self.background_session_model(session)
        } else if requested.is_none() || self.allows_model(&model) {
            Ok(model)
        } else {
            Err("hook model is unavailable in the active settings".into())
        }
    }

    pub(crate) fn background_session_model(&self, session: &str) -> Result<String, String> {
        let model = self.request_model(Backend::Anthropic, session, self.permissions.planning());
        if !model.is_empty() && !self.denies_model(&model) {
            Ok(model.into_owned())
        } else {
            self.default_session_model()
        }
    }

    pub(crate) fn web_fetch_model(&self, session: &str) -> Result<String, String> {
        let config = self.active_gateway_settings();
        let pin = pinned_small_model(|key| {
            config
                .value(key)
                .map(str::to_owned)
                .or_else(|| std::env::var(key).ok())
        });
        if pin.is_none() && crate::providers::uses_foundry(&config) {
            return self.background_session_model(session);
        }
        let model = pin.unwrap_or_else(|| crate::providers::web_fetch_default_model(&config));
        if self.allows_model(&model) {
            Ok(model)
        } else {
            self.background_session_model(session)
        }
    }

    pub fn opus_plan_models(&self) -> Option<(String, String)> {
        let sonnet = self.main_model_id("sonnet");
        if !self.allows_model(&sonnet) {
            return None;
        }
        let planning = self
            .planning_upgrade("opus")
            .unwrap_or_else(|| sonnet.clone());
        Some((sonnet, planning))
    }

    fn planning_upgrade(&self, family: &str) -> Option<String> {
        let model = self.main_model_id(family);
        if self.allows_model(&model) {
            Some(model)
        } else {
            self.allowed_family_model(family)
        }
    }

    pub fn request_model<'model>(
        &self,
        provider: Backend,
        model: &'model str,
        planning: bool,
    ) -> Cow<'model, str> {
        if provider != Backend::Anthropic || self.is_custom_model_option(model) {
            Cow::Borrowed(model)
        } else if model == "haiku" {
            Cow::Owned(
                planning
                    .then(|| self.planning_upgrade("sonnet"))
                    .flatten()
                    .unwrap_or_else(|| self.main_model_id("haiku")),
            )
        } else if is_opus_plan(model) {
            let request = self.opus_plan_models().map_or_else(
                || self.main_model_id("default"),
                |(sonnet, opus)| {
                    if planning { opus } else { sonnet }
                },
            );
            Cow::Owned(
                self.with_context_suffix(request, strip_extended_context_suffix(model).is_some()),
            )
        } else if let Some(base) = strip_extended_context_suffix(model)
            && !self.extended_context_disabled()
        {
            if self.context_capability(model) == ContextCapability::Native {
                Cow::Borrowed(base)
            } else if model.ends_with("[1M]") {
                Cow::Owned(format!("{base}[1m]"))
            } else {
                Cow::Borrowed(model)
            }
        } else {
            Cow::Borrowed(model)
        }
    }

    pub fn fallback_models(&self, flag: Option<&str>, primary: &str) -> Vec<String> {
        let configured = flag.map_or_else(
            || {
                self.model_list("fallbackModel")
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
            },
            |flag| flag.split(',').collect(),
        );
        let limit = FallbackChain::MAX_ALTERNATIVES
            + usize::from(primary == "haiku" || is_opus_plan(primary));
        let mut alternatives = Vec::new();
        for model in configured
            .into_iter()
            .map(str::trim)
            .filter(|model| !model.is_empty())
        {
            let model = self.main_model_id(model);
            if model == primary
                || alternatives.contains(&model)
                || is_opus_plan(&model)
                || requires_explicit_model(&model)
                || !self.allows_model(&model)
            {
                continue;
            }
            alternatives.push(model);
            if alternatives.len() == limit {
                break;
            }
        }
        alternatives
    }

    pub fn refusal_fallbacks(&self, model: &str) -> Vec<(&'static str, String)> {
        if self
            .model_environment(DISABLE_REFUSAL_FALLBACK)
            .as_deref()
            .is_some_and(enabled_switch)
        {
            return Vec::new();
        }
        let model = canonical_id(model);
        let targets: &[(&str, &str)] = match model {
            "claude-opus-5-5" => &[("bio", "claude-opus-5"), ("cyber", "claude-opus-4-8")],
            model if model.starts_with("claude-fable-") => {
                &[("bio", "claude-opus-5"), ("cyber", "claude-opus-4-8")]
            }
            "claude-sonnet-5-5" => &[("cyber", "claude-sonnet-5")],
            "claude-opus-5" => &[("cyber", "claude-opus-4-8")],
            _ => &[],
        };
        targets
            .iter()
            .filter(|(_, fallback)| self.allows_model(fallback))
            .map(|(category, fallback)| (*category, (*fallback).to_owned()))
            .collect()
    }

    pub(crate) fn switch_models_on_flag(&self) -> Option<bool> {
        self.configured_boolean_preference(SWITCH_MODELS_ON_FLAG)
            .map(|(enabled, _)| enabled)
    }

    fn model_list(&self, key: &str) -> Option<&Vec<Value>> {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get(key).and_then(Value::as_array))
    }
}
