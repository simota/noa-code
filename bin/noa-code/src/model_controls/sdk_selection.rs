use super::*;

impl<'a> Controls<'a> {
    pub async fn select_sdk_model(
        &self,
        (backend, model, effort): (Backend, &mut String, &mut String),
        request: &Value,
        api: Option<&Api>,
        record: impl FnOnce(&str, &str) -> io::Result<()>,
    ) -> SdkModelResult {
        let current = self
            .settings
            .request_model(backend, model, false)
            .into_owned();
        let error = |code, message| SdkModelError {
            code,
            message,
            model: Some(current.clone()),
        };
        let (name, override_effort, fast_mode, ultracode) =
            if request["subtype"] == "apply_flag_settings" {
                let flags = crate::settings::sdk::FlagPatch::parse(request)
                    .map_err(|message| error("invalid_request", message))?;
                (
                    flags.model(),
                    flags.effort(),
                    flags.fast_mode(),
                    flags.ultracode(),
                )
            } else {
                let name = match request.get("model") {
                    None | Some(Value::Null) => "default",
                    Some(Value::String(name)) => name,
                    _ => {
                        return Err(error(
                            "invalid_request",
                            "set_model: model must be a string".into(),
                        ));
                    }
                };
                (Some(name), None, None, None)
            };
        let name = if request["subtype"] == "set_model" && backend == Backend::Anthropic {
            let raw = name.expect("model switch includes the model name");
            Some(
                self.sdk_model_name(raw)
                    .map_err(|message| error("catalog_unknown", message))?,
            )
        } else {
            name
        };
        let selected = name
            .map(|name| self.resolve_model(backend, name))
            .transpose()
            .map_err(|(code, message)| error(code, message))?
            .unwrap_or_else(|| model.clone());
        if request["subtype"] == "set_model"
            && let Some(name) = name
        {
            self.confirm_selection(backend, name, &selected, api)
                .await
                .map_err(|(code, message)| error(code, message))?;
        }
        if request["subtype"] == "validate_agent_model" {
            return Ok(self
                .settings
                .request_model(backend, &selected, false)
                .into_owned());
        }
        let mut prepared = if let Some(hooks) = &self.switch_hooks
            && matches!(
                request["subtype"].as_str(),
                Some("set_model" | "apply_flag_settings")
            )
            && name.is_some()
        {
            hooks
                .before(
                    self.settings,
                    (backend, model, &selected),
                    (SwitchSource::Sdk, name, false),
                )
                .await
                .map_err(|message| error("blocked_by_hook", message))?
        } else {
            PreparedSwitch::default()
        };
        let selected_effort = if let Some(level) = override_effort {
            self.resolve_sdk_effort(backend, &selected, level, "high")
        } else if selected != *model {
            self.effective_effort(backend, &selected, None, "high")
        } else {
            effort.clone()
        };
        if *model != selected || *effort != selected_effort {
            record(&selected, &selected_effort).map_err(|failure| {
                error(
                    "cannot_save_model",
                    format!("Cannot record model selection: {failure}"),
                )
            })?;
            *model = selected;
            *effort = selected_effort;
        }
        if let Some(level) = override_effort {
            self.sdk_effort.set(Some(level));
        }
        if let Some(value) = fast_mode {
            self.apply_sdk_fast_mode(value);
        }
        if let Some(requested) = ultracode {
            self.session_ultracode.set(Some(requested));
        }
        if let Some(hooks) = &self.switch_hooks {
            hooks.select(backend, model);
            drop(hooks.after(&mut prepared));
            hooks
                .directories
                .note_model_switch_messages(prepared.into_messages());
        }
        Ok(self
            .settings
            .request_model(backend, model, false)
            .into_owned())
    }

    fn sdk_model_name<'n>(&self, raw: &'n str) -> Result<&'n str, String> {
        let name = if self.settings.is_custom_model_option(raw) {
            raw
        } else {
            let name = raw.trim();
            if name.eq_ignore_ascii_case("default") {
                "default"
            } else {
                name
            }
        };
        if name.is_empty()
            || name.chars().any(char::is_whitespace)
                && self.settings.direct_anthropic_endpoint()
                && !self.accepts_local_model(name)
        {
            let label = crate::model_diagnostics::model_diagnostic_label(name);
            let label = if label.is_empty() {
                "(unrecognized model name)"
            } else {
                &label
            };
            let spelling = name.split_whitespace().collect::<Vec<_>>().join("-");
            let hint = self.settings.model_typo_suggestion(&spelling).map_or_else(
                || "Run /model to see available models.".into(),
                |suggestion| format!("Did you mean '{suggestion}'?"),
            );
            return Err(format!(
                "Model \"{label}\" is not a recognized model id. {hint}"
            ));
        }
        Ok(name)
    }
}
