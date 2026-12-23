use super::*;

impl<'a> Controls<'a> {
    pub fn effective_effort(
        &self,
        provider: Backend,
        model: &str,
        explicit: Option<&str>,
        fallback: &str,
    ) -> String {
        if explicit.is_none()
            && let Some(level) = self.sdk_effort.get()
        {
            return self.resolve_sdk_effort(provider, model, level, fallback);
        }
        let session_effort = self.session_effort.borrow();
        let requested = explicit
            .or(session_effort.as_deref())
            .or(self.requested_effort);
        if provider == Backend::Anthropic {
            let model = self.settings.request_model(provider, model, false);
            self.settings.effort(
                &model,
                requested,
                &self.settings.default_model_effort(&model, fallback),
            )
        } else {
            requested.unwrap_or(fallback).into()
        }
    }

    pub(super) fn resolve_sdk_effort(
        &self,
        provider: Backend,
        model: &str,
        level: &str,
        fallback: &str,
    ) -> String {
        if provider == Backend::Anthropic {
            let model = self.settings.request_model(provider, model, false);
            self.settings.sdk_effort(
                &model,
                level,
                &self.settings.default_model_effort(&model, fallback),
            )
        } else {
            if level == "auto" { fallback } else { level }.into()
        }
    }

    pub(crate) fn has_sdk_effort(&self) -> bool {
        self.sdk_effort.get().is_some()
    }

    pub(crate) fn ultrathink_effort(
        &self,
        provider: Backend,
        config: &SessionConfig,
    ) -> Option<&'static str> {
        if provider != Backend::Anthropic
            || !self.settings.direct_anthropic_endpoint()
            || matches!(config.effort.as_str(), "xhigh" | "max")
        {
            return None;
        }
        let model = self.settings.request_model(
            provider,
            &config.model,
            self.settings.permissions.planning(),
        );
        let reference = self.settings.model_behavior_reference(&model);
        (matches!(
            canonical_id(reference),
            "claude-opus-5-5"
                | "claude-sonnet-5-5"
                | "claude-haiku-5-5"
                | "claude-fable-5-1"
                | "claude-fable-5-2"
        ) && self.effective_effort(provider, &model, Some("xhigh"), &config.effort) == "xhigh")
            .then_some("xhigh")
    }

    pub(crate) fn sdk_applied_model(
        &self,
        provider: Backend,
        model: &str,
        effort: &str,
    ) -> crate::settings::sdk::AppliedModel {
        let ultracode_available = self.ultracode_available(provider, model);
        crate::settings::sdk::AppliedModel {
            model: self
                .settings
                .request_model(provider, model, self.settings.permissions.planning())
                .into_owned(),
            effort: effort.to_owned(),
            fast_mode: self.fast_mode_status(provider),
            ultracode_requested: self
                .session_ultracode
                .get()
                .or(self.launch_ultracode.then_some(true))
                .or_else(|| self.settings.ultracode_preference()),
            ultracode_available,
        }
    }

    pub(crate) fn ultracode_available(&self, provider: Backend, model: &str) -> bool {
        if self.settings.workflows_disabled() || provider != Backend::Anthropic {
            return false;
        }
        let request_model =
            self.settings
                .request_model(provider, model, self.settings.permissions.planning());
        self.supports_xhigh_effort(&request_model)
    }

    fn supports_xhigh_effort(&self, model: &str) -> bool {
        let behavior = self.settings.model_behavior(model);
        let reference = canonical_id(behavior.reference_model(model));
        behavior.supports("xhigh_effort").unwrap_or_else(|| {
            matches!(reference, "claude-opus-4-7" | "claude-opus-4-8")
                || [
                    "claude-fable-",
                    "claude-opus-5",
                    "claude-sonnet-5",
                    "claude-haiku-5-5",
                ]
                .iter()
                .any(|prefix| reference.starts_with(prefix))
        })
    }

    pub(crate) fn ultracode_active(&self, provider: Backend, model: &str) -> bool {
        let requested = self
            .session_ultracode
            .get()
            .or(self.launch_ultracode.then_some(true))
            .or_else(|| self.settings.ultracode_preference())
            .unwrap_or(false);
        requested && self.ultracode_available(provider, model)
    }

    pub fn routed_effort(&self, backend: Backend, model: &str, route_default: &str) -> String {
        if let Some(level) = self.sdk_effort.get() {
            return self.resolve_sdk_effort(backend, model, level, route_default);
        }
        let session_effort = self.session_effort.borrow();
        let requested = session_effort.as_deref().or(self.requested_effort);
        if backend == Backend::Anthropic {
            let model = self.settings.request_model(backend, model, false);
            self.settings.effort(&model, requested, route_default)
        } else {
            requested.unwrap_or(route_default).into()
        }
    }

    pub(super) fn ultracode_command(&self, argument: &str, current: &SelectedModel) -> String {
        match argument {
            "off" => {
                self.session_ultracode.set(Some(false));
                format!(
                    "Ultracode off. Effort stays {}.",
                    tui::safe_text(&current.effort)
                )
            }
            "" | "on" => {
                let model = self.settings.request_model(
                    current.backend,
                    &current.model,
                    self.settings.permissions.planning(),
                );
                let supports_xhigh = self.supports_xhigh_effort(&model);
                if self.settings.workflows_disabled() {
                    "Dynamic workflows are disabled. Ultracode requires them.".into()
                } else if current.backend != Backend::Anthropic || !supports_xhigh {
                    format!("Ultracode is unavailable on {}.", tui::safe_text(&model))
                } else {
                    self.session_ultracode.set(Some(true));
                    format!(
                        "Ultracode on. Effort stays {}.",
                        tui::safe_text(&current.effort)
                    )
                }
            }
            _ => "Usage: /effort ultracode [on|off]".into(),
        }
    }
}
