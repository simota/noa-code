use super::*;

#[derive(Default)]
pub(crate) struct ModelPicker {
    pub(crate) options: Vec<(String, Option<String>)>,
    pub(crate) selected: usize,
    pub(crate) details: ModelPickerDetails,
    pub(crate) unavailable: Vec<(String, String)>,
    pub(crate) current: Option<usize>,
    pub(crate) notes: BTreeMap<String, String>,
}

pub(crate) type ModelPickerDetails = BTreeMap<String, (String, Option<String>)>;

pub(crate) enum ModelPickerRequest {
    Show,
    Select(tui::SettingChoice),
}

impl ModelPickerRequest {
    pub(crate) fn parse(request: &Value) -> Result<Self, String> {
        match request.get("choice") {
            None => Ok(Self::Show),
            Some(choice) => serde_json::from_value(choice.clone())
                .map(|(value, save, effort)| {
                    Self::Select(tui::SettingChoice {
                        value,
                        save,
                        effort,
                    })
                })
                .map_err(|error| format!("Invalid model selection: {error}")),
        }
    }
}

pub(crate) enum ModelPickerReply {
    Menu(ModelPicker),
    Applied { message: String },
}

impl ModelPickerReply {
    pub(crate) fn into_wire(self) -> Value {
        match self {
            Self::Menu(picker) => serde_json::json!({
                "menu": [picker.options, picker.selected],
                "details": picker.details,
                "unavailable": picker.unavailable,
                "current": picker.current,
                "notes": picker.notes
            }),
            Self::Applied { message } => serde_json::json!({"message": message}),
        }
    }

    pub(crate) fn from_wire(value: &Value) -> serde_json::Result<Self> {
        if let Some(message) = value["message"].as_str() {
            return Ok(Self::Applied {
                message: message.to_owned(),
            });
        }
        let (options, selected) = serde_json::from_value(value["menu"].clone())?;
        let details =
            serde_json::from_value::<Option<ModelPickerDetails>>(value["details"].clone())?
                .unwrap_or_default();
        let unavailable =
            serde_json::from_value::<Option<Vec<(String, String)>>>(value["unavailable"].clone())?
                .unwrap_or_default();
        let current = serde_json::from_value::<Option<usize>>(value["current"].clone())?;
        let notes =
            serde_json::from_value::<Option<BTreeMap<String, String>>>(value["notes"].clone())?
                .unwrap_or_default();
        Ok(Self::Menu(ModelPicker {
            options,
            selected,
            details,
            unavailable,
            current,
            notes,
        }))
    }
}

const MODELS: [&str; 6] = ["default", "opus", "fable", "sonnet", "haiku", "opusplan"];

const MODEL_FAMILIES: [(&str, &str); 4] = [
    ("opus", "Opus"),
    ("fable", "Fable"),
    ("sonnet", "Sonnet"),
    ("haiku", "Haiku"),
];

pub(crate) fn picker_model_name(id: &str) -> String {
    let lowercase = strip_extended_context_suffix(id)
        .unwrap_or(id)
        .to_ascii_lowercase();
    let Some((_, model)) = lowercase.split_once("claude-") else {
        return id.into();
    };
    let mut parts = model.split('-');
    let family = match parts.next().unwrap_or_default() {
        "haiku" => "Haiku",
        "sonnet" => "Sonnet",
        "opus" => "Opus",
        "fable" => "Fable",
        "mythos" => "Mythos",
        _ => return id.into(),
    };
    let Some(major) = parts
        .next()
        .filter(|part| part.len() <= 2 && part.parse::<u8>().is_ok())
    else {
        return id.into();
    };
    match parts
        .next()
        .filter(|part| part.len() <= 2 && part.parse::<u8>().is_ok())
    {
        Some(minor) => format!("{family} {major}.{minor}"),
        None => format!("{family} {major}"),
    }
}

fn pinned_picker_details(
    settings: &Settings,
    alias: &str,
    family: &str,
    id: &str,
) -> (String, Option<String>) {
    let version = strip_extended_context_suffix(id).unwrap_or(id);
    let source = settings.model_override_source(version).unwrap_or(version);
    let version = match source.split_once("anthropic.") {
        Some((_, provider_id)) => provider_id
            .rsplit_once("-v")
            .map_or(provider_id, |(model, _)| model),
        None => source,
    };
    let version = version.replace('@', "-");
    let recognized = known_anthropic_model_id(&version);
    let (name, description) = settings.pinned_model_display(alias);
    let name = name.unwrap_or_else(|| {
        if recognized {
            picker_model_name(&version)
        } else {
            id.into()
        }
    });
    let description = description.unwrap_or_else(|| {
        if recognized {
            format!("Custom {family} model ({id})")
        } else {
            format!("Custom {family} model")
        }
    });
    (name, Some(description))
}

impl<'a> Controls<'a> {
    pub(super) fn model_unavailability(
        &self,
        availability: &ModelAvailability,
        model: &str,
    ) -> Option<ModelUnavailability> {
        let version = strip_extended_context_suffix(model).unwrap_or(model);
        let wire_model = self
            .settings
            .model_overrides()
            .get(version)
            .map_or(version, String::as_str);
        availability.unavailable(strip_extended_context_suffix(wire_model).unwrap_or(wire_model))
    }

    pub(crate) fn model_picker(&self, current: &SelectedModel) -> ModelPicker {
        let mut options = Vec::new();
        let mut details = ModelPickerDetails::new();
        let mut unavailable = Vec::new();
        let mut unavailable_models = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut resolved_models = BTreeSet::new();
        let mut selected = None;
        let mut notes = BTreeMap::new();
        let anthropic = current.backend == Backend::Anthropic;
        let current_base = strip_extended_context_suffix(&current.model).unwrap_or(&current.model);
        let current_mapping = self.settings.model_overrides().get(current_base);
        let availability = self.model_availability.as_ref().and_then(|read| read());
        let planning = self.settings.permissions.planning();
        let extended_disabled = anthropic && self.settings.extended_context_disabled();
        let picker_model = |name: &str| {
            if extended_disabled && strip_extended_context_suffix(name).is_some() {
                return None;
            }
            let model = self.resolve_allowed_model(current.backend, name).ok()?;
            let active = self
                .settings
                .request_model(current.backend, &model, planning);
            let problem = availability
                .as_ref()
                .and_then(|access| self.model_unavailability(access, &active));
            match problem {
                Some(ModelUnavailability::NotFound | ModelUnavailability::AccessDenied) => None,
                _ => Some((model, problem)),
            }
        };
        let replace = anthropic
            && self.settings.replaces_builtin_model_picker()
            && self.settings.configured_model_picker_rows().any(|row| {
                row["model"]
                    .as_str()
                    .is_some_and(|model| picker_model(model).is_some())
            });
        let pinned: BTreeMap<_, _> = MODEL_FAMILIES
            .into_iter()
            .filter(|_| anthropic && !replace)
            .filter_map(|(alias, family)| {
                self.settings
                    .pinned_main_model(alias)
                    .map(|model| (alias, (family, model)))
            })
            .collect();
        let (direct, gateway) = self.picker_endpoint();
        let custom = self
            .settings
            .custom_model_option()
            .filter(|_| anthropic && !replace);
        let custom_label = self.settings.model_environment(CUSTOM_MODEL_NAME);
        let custom_description = self
            .settings
            .model_environment(CUSTOM_MODEL_DESCRIPTION)
            .or_else(|| custom.as_ref().map(|id| format!("Custom model ({id})")));
        let builtins = if anthropic && !replace {
            MODELS.as_slice()
        } else {
            &["default"]
        };
        let names = builtins
            .iter()
            .copied()
            .filter(|name| *name != "fable" || direct || pinned.contains_key(name))
            .chain(
                [("opus", "opus[1m]"), ("sonnet", "sonnet[1m]")]
                    .into_iter()
                    .filter_map(|(family, option)| {
                        (anthropic
                            && !replace
                            && !extended_disabled
                            && !pinned.contains_key(family)
                            && self
                                .settings
                                .has_extended_context_variant(&self.settings.main_model_id(family)))
                        .then_some(option)
                    }),
            )
            .chain(self.settings.configured_models().filter(|id| {
                anthropic
                    && !replace
                    && custom.as_deref() != Some(*id)
                    && !self.gateway_models.iter().any(|model| model.id == *id)
                    && !self
                        .settings
                        .configured_model_picker_rows()
                        .any(|row| row["model"].as_str() == Some(*id))
            }))
            .map(|name| (name, None))
            .chain(
                self.gateway_models
                    .iter()
                    .filter(|model| {
                        anthropic
                            && !replace
                            && custom.as_deref() != Some(&model.id)
                            && !self
                                .settings
                                .configured_model_picker_rows()
                                .any(|row| row["model"].as_str() == Some(&model.id))
                    })
                    .map(|model| {
                        (
                            model.id.as_str(),
                            Some((
                                model.display_name.as_deref(),
                                model.description.as_deref().or(Some("From gateway")),
                            )),
                        )
                    }),
            )
            .chain(custom.as_deref().map(|id| {
                (
                    id,
                    Some((custom_label.as_deref(), custom_description.as_deref())),
                )
            }))
            .chain(
                self.settings
                    .configured_model_picker_rows()
                    .filter(|_| anthropic)
                    .filter_map(|row| {
                        Some((
                            row["model"].as_str()?,
                            Some((row["label"].as_str(), row["description"].as_str())),
                        ))
                    }),
            )
            .chain([(current.model.as_str(), None)]);
        for (name, description) in names {
            let Some((model, problem)) = picker_model(name) else {
                continue;
            };
            if seen.contains(name) {
                continue;
            }
            let resolved = self.settings.request_model(current.backend, &model, false);
            let canonical = canonical_id(&resolved);
            let identity = if canonical.starts_with("claude-fable-") {
                canonical
            } else {
                &resolved
            };
            let unique = resolved_models.insert(identity.to_owned());
            let base = strip_extended_context_suffix(&resolved).unwrap_or(&resolved);
            let mapped = self.settings.model_overrides().get(base);
            let pin = pinned
                .get(name)
                .filter(|(_, pin)| resolved == pin.as_str() || mapped == Some(pin));
            if !builtins.contains(&name)
                && pinned.values().any(|(_, model)| {
                    !unique && model == identity
                        || mapped == Some(model) && resolved_models.contains(model)
                })
            {
                continue;
            }
            if !unique && !replace && description.is_some() {
                continue;
            }
            seen.insert(name);
            let detail = picker_detail(self.settings, name, &resolved, pin, gateway, description);
            if let Some(problem) = problem {
                let active_route = self
                    .settings
                    .request_model(current.backend, &model, planning);
                if unavailable_models.insert(active_route.into_owned())
                    || replace && description.is_some()
                {
                    unavailable.push((
                        detail.map_or_else(|| picker_model_name(&model), |(label, _)| label),
                        problem.reason().to_owned(),
                    ));
                }
                continue;
            }
            let active = model == current.model
                || pin.is_some()
                    && (resolved == current.model
                        || current_mapping.is_some_and(|target| target == resolved.as_ref()));
            if active && selected.is_none() {
                selected = Some(options.len());
            }
            let effort = (anthropic
                && self.settings.model_behavior(&resolved).supports_effort() != Some(false))
            .then(|| {
                if active {
                    current.effort.clone()
                } else {
                    self.effective_effort(current.backend, &model, None, "high")
                }
            });
            if detail.is_none()
                && let Some(note) = self.alias_note(current.backend, name, &model, &resolved)
            {
                notes.insert(name.to_owned(), note);
            }
            if let Some(detail) = detail {
                details.insert(name.to_owned(), detail);
            }
            options.push((name.to_owned(), effort));
        }
        ModelPicker {
            options,
            selected: selected.unwrap_or(0),
            details,
            unavailable,
            current: selected,
            notes,
        }
    }

    fn alias_note(
        &self,
        backend: Backend,
        name: &str,
        model: &str,
        resolved: &str,
    ) -> Option<String> {
        if !MODELS.contains(&name) {
            return None;
        }
        let otherwise = picker_model_name(resolved);
        let planning = picker_model_name(&self.settings.request_model(backend, model, true));
        if planning != otherwise {
            return Some(format!("{planning} in plan mode, {otherwise} otherwise"));
        }
        (otherwise != name).then_some(otherwise)
    }

    pub(crate) async fn attached_picker(
        &self,
        request: ModelPickerRequest,
        (backend, model, effort): (Backend, &mut String, &mut String),
        record: impl FnOnce(&str, &str) -> io::Result<()>,
    ) -> Result<ModelPickerReply, String> {
        let mut current = SelectedModel {
            backend,
            model: model.clone(),
            effort: effort.clone(),
        };
        let ModelPickerRequest::Select(choice) = request else {
            return Ok(ModelPickerReply::Menu(self.model_picker(&current)));
        };
        let message = match self.model_choice(&current, &choice) {
            Action::Notice(message) => message,
            Action::Change(pick) => {
                let prepared = self
                    .prepare_change(
                        Command::ModelChoice(&choice),
                        &current,
                        &pick,
                        None,
                        Environment::Print,
                    )
                    .await?;
                let report = self
                    .accept_recorded(pick, &mut current, record)
                    .map_err(|error| format!("Cannot record model selection: {error}"))?;
                self.complete_change(prepared, report).await
            }
            Action::AutoCompact(_) => unreachable!("model selection"),
        };
        *model = current.model;
        *effort = current.effort;
        Ok(ModelPickerReply::Applied { message })
    }

    fn picker_endpoint(&self) -> (bool, bool) {
        let endpoint = self.settings.model_environment(ANTHROPIC_BASE_URL);
        let url = endpoint
            .as_deref()
            .and_then(|base| reqwest::Url::parse(base).ok());
        let host = url.as_ref().and_then(reqwest::Url::host_str);
        let direct = endpoint.is_none()
            || host.is_some_and(|host| host.trim_end_matches('.') == "api.anthropic.com");
        let gateway = !direct && url.is_some_and(|url| matches!(url.scheme(), "http" | "https"));
        (direct, gateway)
    }
}

fn picker_detail(
    settings: &Settings,
    name: &str,
    resolved: &str,
    pin: Option<&(&str, String)>,
    gateway: bool,
    description: Option<(Option<&str>, Option<&str>)>,
) -> Option<(String, Option<String>)> {
    if let Some((family, pin)) = pin.filter(|_| gateway) {
        Some(pinned_picker_details(settings, name, family, pin))
    } else if description.is_none()
        && strip_extended_context_suffix(name).is_some()
        && strip_extended_context_suffix(resolved).is_some()
    {
        Some((
            format!("{} (1M context)", picker_model_name(resolved)),
            None,
        ))
    } else {
        description.map(|(label, description)| {
            let label = label
                .filter(|label| !label.trim().is_empty() && *label != name)
                .map(str::to_owned)
                .unwrap_or_else(|| picker_model_name(name));
            (label, description.map(str::to_owned))
        })
    }
}
