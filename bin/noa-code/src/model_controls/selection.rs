use super::*;

fn is_model_alias(name: &str) -> bool {
    let base = strip_extended_context_suffix(name).unwrap_or(name);
    matches!(
        base,
        "opus" | "fable" | "sonnet" | "haiku" | "opusplan" | "best"
    )
}

fn model_confirmation_error(label: &str, error: ModelError) -> (&'static str, String) {
    if error.is_model_not_found(None) {
        return ("model_not_found", format!("Model '{label}' not found"));
    }
    match error {
        ModelError::Transport(_) => (
            "check_unreachable",
            "Network error. Please check your internet connection · model not changed".into(),
        ),
        ModelError::Http { status, body, .. } => {
            let value = serde_json::from_str::<Value>(&body).unwrap_or(Value::Null);
            let detail = value["error"]["message"]
                .as_str()
                .unwrap_or("Request failed");
            (
                "model_validation_failed",
                format!(
                    "API error: {status} {} · model not changed",
                    tui::safe_text(detail)
                ),
            )
        }
        error => (
            "model_validation_failed",
            format!("{} · model not changed", tui::safe_text(&error.to_string())),
        ),
    }
}

const CONFIG_MODELS: [&str; 10] = [
    "default",
    "sonnet",
    "opus",
    "haiku",
    "fable",
    "best",
    "sonnet[1m]",
    "opus[1m]",
    "fable[1m]",
    "opusplan",
];

impl<'a> Controls<'a> {
    pub(super) fn model_choice(
        &self,
        current: &SelectedModel,
        choice: &tui::SettingChoice,
    ) -> Action {
        let name = &choice.value;
        let model = match self.resolve_model(current.backend, name) {
            Ok(model) => model,
            Err((_, error)) => return Action::Notice(error),
        };
        let effort = choice.effort.as_deref();
        if effort.is_some_and(|level| !EFFORTS.contains(&level)) {
            return Action::Notice("Invalid model effort.".into());
        }
        let save = choice.save
            && current.backend == Backend::Anthropic
            && !requires_explicit_model(name)
            && !requires_explicit_model(&model);
        let effective_effort = if model == current.model && effort.is_none() {
            current.effort.clone()
        } else {
            self.effective_effort(current.backend, &model, effort, "high")
        };
        Action::Change(Choice {
            requested_model: Some(name.clone()),
            message: format!(
                "Set model to `{}`{}",
                tui::safe_text(&model),
                if save { "" } else { " for this session only" }
            ),
            saved_model: save.then(|| {
                if name == "default" {
                    name.clone()
                } else {
                    model.clone()
                }
            }),
            model: Some(model),
            effective_effort,
            effort: choice.effort.clone(),
            save_effort: save && effort.is_some_and(|level| level != "max"),
            fast_mode: None,
        })
    }

    pub(super) fn configure_model(&self, current: &SelectedModel, name: &str) -> Action {
        if current.backend != Backend::Anthropic {
            return Action::Notice(
                "/config model is available with the Anthropic provider.".into(),
            );
        }
        let name = name.to_ascii_lowercase();
        let model = CONFIG_MODELS
            .contains(&name.as_str())
            .then(|| self.resolve_model(current.backend, &name).ok())
            .flatten();
        let Some(model) = model else {
            let available: Vec<_> = CONFIG_MODELS
                .into_iter()
                .filter(|name| self.resolve_model(current.backend, name).is_ok())
                .collect();
            return Action::Notice(format!(
                "Model takes one of: {}. For a specific model ID, use /model.",
                available.join(", ")
            ));
        };
        let save = !requires_explicit_model(&model);
        let effective_effort = if model == current.model {
            current.effort.clone()
        } else {
            self.effective_effort(current.backend, &model, None, "high")
        };
        Action::Change(Choice {
            requested_model: Some(name.clone()),
            model: Some(model),
            effective_effort,
            effort: None,
            save_effort: false,
            fast_mode: None,
            message: format!(
                "Set Model to {name}{}",
                if save { "" } else { " for this session only" }
            ),
            saved_model: save.then_some(name),
        })
    }

    pub(super) fn resolve_model(
        &self,
        backend: Backend,
        name: &str,
    ) -> Result<String, (&'static str, String)> {
        let model = self.resolve_allowed_model(backend, name)?;
        if backend == Backend::Anthropic
            && let Some(availability) = self.model_availability.as_ref().and_then(|read| read())
            && let Some(problem) = self.model_unavailability(
                &availability,
                &self
                    .settings
                    .request_model(backend, &model, self.settings.permissions.planning()),
            )
        {
            let code = if problem == ModelUnavailability::NotFound {
                "model_not_found"
            } else {
                "model_unavailable"
            };
            return Err((
                code,
                format!(
                    "Model {} is unavailable. {}",
                    tui::safe_text(&model),
                    problem.reason()
                ),
            ));
        }
        Ok(model)
    }

    pub(super) fn resolve_allowed_model(
        &self,
        backend: Backend,
        name: &str,
    ) -> Result<String, (&'static str, String)> {
        if backend == Backend::Anthropic && self.settings.is_custom_model_option(name) {
            return if self.settings.allows_model(name) {
                Ok(name.into())
            } else {
                Err((
                    "restricted_by_org",
                    format!(
                        "Model {} is unavailable in the active settings.",
                        tui::safe_text(name)
                    ),
                ))
            };
        }
        let lower = name.to_ascii_lowercase();
        let name = if backend == Backend::Anthropic && is_model_alias(&lower) {
            lower.as_str()
        } else {
            name
        };
        let extended = (backend == Backend::Anthropic)
            .then(|| strip_extended_context_suffix(name))
            .flatten();
        let base = extended.unwrap_or(name);
        if base.is_empty()
            || name.len() > 256
            || if backend == Backend::Anthropic {
                base.chars().any(char::is_control)
                    || base.chars().any(char::is_whitespace)
                        && self.settings.direct_anthropic_endpoint()
                        && !self.accepts_local_model(name)
            } else {
                !base
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:/".contains(&byte))
            }
        {
            if backend == Backend::Anthropic {
                return Err((
                    "model_not_found",
                    format!(
                        "Model '{}' not found",
                        crate::model_diagnostics::model_diagnostic_label(name)
                    ),
                ));
            }
            return Err((
                "catalog_unknown",
                format!("Invalid model name {}", tui::safe_text(name)),
            ));
        }
        if backend == Backend::Anthropic {
            if extended.is_some() {
                self.check_extended_context(name, base)?;
            }
            if name == "default" {
                return self
                    .settings
                    .default_session_model()
                    .map_err(|error| ("restricted_by_org", error));
            }
            if base == "opusplan" {
                return self
                    .settings
                    .opus_plan_models()
                    .map(|_| name.to_owned())
                    .ok_or_else(|| {
                        (
                            "restricted_by_org",
                            "Model opusplan is unavailable in the active settings.".into(),
                        )
                    });
            }
            let model = self.settings.main_model_id(name);
            if !self.settings.allows_model(&model) {
                return Err((
                    "restricted_by_org",
                    format!(
                        "Model {} is unavailable in the active settings.",
                        tui::safe_text(&model)
                    ),
                ));
            }
            Ok(if name == "haiku" { name.into() } else { model })
        } else {
            backend
                .model((name != "default").then(|| name.to_owned()))
                .map_err(|error| ("catalog_unknown", error))
        }
    }

    fn check_extended_context(&self, name: &str, base: &str) -> Result<(), (&'static str, String)> {
        if base == "haiku" {
            return Err((
                "alias_1m_unsupported",
                "'haiku[1m]' isn't available: the haiku setting switches models in plan mode and has no 1M form. Run /model haiku, or /model sonnet[1m] for a 1M context window.".into(),
            ));
        }
        if self.settings.extended_context_disabled()
            && (base != "opus"
                || !self
                    .settings
                    .has_native_extended_context(&self.settings.main_model_id(base)))
        {
            let alias = matches!(base, "opus" | "sonnet" | "fable" | "opusplan" | "best");
            return Err((
                if alias {
                    "alias_1m_disabled"
                } else {
                    "unavailable_for_account"
                },
                format!(
                    "1M context is turned off here (CLAUDE_CODE_DISABLE_1M_CONTEXT is set), so '{}' isn't available. Run /model {} instead.",
                    tui::safe_text(name),
                    tui::safe_text(base)
                ),
            ));
        }
        Ok(())
    }

    pub(super) fn accepts_local_model(&self, name: &str) -> bool {
        name == "default"
            || is_model_alias(&name.to_ascii_lowercase())
            || self.settings.is_custom_model_option(name)
            || self
                .settings
                .configured_model_picker_rows()
                .any(|row| row["model"].as_str() == Some(name))
    }

    pub(super) async fn confirm_selection(
        &self,
        backend: Backend,
        name: &str,
        model: &str,
        api: Option<&Api>,
    ) -> Result<(), (&'static str, String)> {
        if backend != Backend::Anthropic || self.accepts_local_model(name) {
            return Ok(());
        }
        let label = crate::model_diagnostics::model_diagnostic_label(name);
        let existing = api
            .cloned()
            .or_else(|| self.confirmation_api.borrow().clone());
        let api = if let Some(api) = existing {
            api
        } else {
            let mut api = backend.api_for(Some(self.settings)).map_err(|message| {
                (
                    "model_validation_failed",
                    format!("{} · model not changed", tui::safe_text(&message)),
                )
            })?;
            backend.configure_request(&mut api, self.settings);
            self.confirmation_api.replace(Some(api.clone()));
            api
        };
        let client = api.anthropic_client_for(model.to_owned());
        match tokio::time::timeout(Duration::from_secs(15), client.confirm_model()).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(model_confirmation_error(&label, error)),
            Err(_) => Err((
                "model_validation_timeout",
                format!(
                    "Couldn't confirm model \"{label}\" with the API. Try again, or run /model to see available models."
                ),
            )),
        }
    }
}
