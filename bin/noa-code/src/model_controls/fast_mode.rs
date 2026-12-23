use super::command::notice;
use super::*;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum FastPreference {
    #[default]
    Off,
    Opus,
    Fable,
    Any,
}

impl FastPreference {
    fn for_model(model: &str) -> Self {
        if matches!(model, "claude-fable-5-2" | "claude-mythos-5-2") {
            Self::Fable
        } else {
            Self::Opus
        }
    }

    pub(super) fn applies(self, backend: Backend, model: &str) -> bool {
        backend == Backend::Anthropic
            && supports_fast_mode(model)
            && (self == Self::Any || self == Self::for_model(model))
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Opus => "opus",
            Self::Fable => "fable",
            Self::Any => "any",
        }
    }
}

impl TryFrom<&Value> for FastPreference {
    type Error = io::Error;

    fn try_from(value: &Value) -> io::Result<Self> {
        match value.as_str() {
            Some("off") => Ok(Self::Off),
            Some("opus") => Ok(Self::Opus),
            Some("fable") => Ok(Self::Fable),
            Some("any") => Ok(Self::Any),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid carried fast mode preference.",
            )),
        }
    }
}

pub(crate) struct FastModeHandoff {
    pub(super) preference: FastPreference,
    pub(super) turn_preference: Option<FastPreference>,
    cooldown_until_ms: Option<u64>,
}

impl FastModeHandoff {
    pub(crate) fn record(&self) -> Value {
        serde_json::json!({
            "preference": self.preference.as_str(),
            "turn_preference": self.turn_preference.map(FastPreference::as_str),
            "cooldown_until_ms": self.cooldown_until_ms,
        })
    }

    pub(crate) fn from_record(record: &Value) -> io::Result<Self> {
        let turn = &record["turn_preference"];
        let cooldown = &record["cooldown_until_ms"];
        let cooldown_until_ms = if cooldown.is_null() {
            None
        } else {
            Some(cooldown.as_u64().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid carried fast mode deadline.",
                )
            })?)
        };
        Ok(Self {
            preference: FastPreference::try_from(&record["preference"])?,
            turn_preference: (!turn.is_null())
                .then(|| FastPreference::try_from(turn))
                .transpose()?,
            cooldown_until_ms,
        })
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct FastOptions {
    pub(super) preference: FastPreference,
    pub(super) print_opt_in: Option<bool>,
    pub(super) turn_preference: Option<FastPreference>,
}

pub(crate) struct FastModeStatus {
    pub(super) options: Arc<RwLock<FastOptions>>,
    cooldown: FastModeCooldown,
    pub(super) provider: Backend,
    disabled_reason: Option<&'static str>,
    default_model_allowed: bool,
    model_references: BTreeMap<String, String>,
}

impl FastModeStatus {
    pub(crate) fn print_opt_in(&self) -> Option<bool> {
        self.options.read().expect("fast mode options").print_opt_in
    }

    pub(crate) fn write_to(&self, value: &mut Value, model: &str, during_turn: bool) {
        let model = self
            .model_references
            .get(model)
            .map_or(model, String::as_str);
        let options = *self.options.read().expect("fast mode options");
        let preference = if during_turn {
            options.turn_preference.unwrap_or(options.preference)
        } else {
            options.preference
        };
        let disabled_reason = self
            .disabled_reason
            .or_else(|| (options.print_opt_in != Some(true)).then_some("sdk_opt_in_required"))
            .or_else(|| {
                (!supports_fast_mode(model) && !self.default_model_allowed)
                    .then_some("model_not_allowed")
            });
        let state = if disabled_reason.is_none() && preference.applies(self.provider, model) {
            if self.cooldown.until().is_some() {
                "cooldown"
            } else {
                "on"
            }
        } else {
            "off"
        };
        value["fast_mode_state"] = Value::from(state);
        if let Some(reason) = disabled_reason {
            value["fast_mode_disabled_reason"] = Value::from(reason);
        }
    }
}

impl<'a> Controls<'a> {
    pub(crate) fn with_fast_mode(self, print: bool) -> Self {
        let settings = self.settings;
        let fast = if settings.fast_mode_disabled() || print && self.managed_fast_opt_in_required()
        {
            FastPreference::Off
        } else if let Some(enabled) = settings.flag_fast_mode {
            if enabled {
                FastPreference::Any
            } else {
                FastPreference::Off
            }
        } else if print || settings.fast_mode_per_session() {
            FastPreference::Off
        } else {
            match settings.personal_fast_mode() {
                Some("fable") => FastPreference::Fable,
                Some("opus") => FastPreference::Opus,
                _ => FastPreference::Off,
            }
        };
        *self.fast_options.write().expect("fast mode options") = FastOptions {
            preference: fast,
            print_opt_in: settings.flag_fast_mode,
            turn_preference: None,
        };
        self
    }

    fn managed_fast_opt_in_required(&self) -> bool {
        self.settings
            .managed_fast_setting("fastModePerSessionOptIn")
            == Some(true)
    }

    pub(super) fn apply_sdk_fast_mode(&self, value: Option<bool>) {
        let opt_in = value.or(self.settings.flag_fast_mode);
        let preference = if opt_in == Some(true)
            && !self.settings.fast_mode_disabled()
            && !self.managed_fast_opt_in_required()
        {
            FastPreference::Any
        } else {
            FastPreference::Off
        };
        let mut options = self.fast_options.write().expect("fast mode options");
        options.preference = preference;
        options.print_opt_in = opt_in;
    }

    pub(crate) fn fast_mode_handoff(&self) -> FastModeHandoff {
        let options = *self.fast_options.read().expect("fast mode options");
        let cooldown_until_ms = self
            .fast_cooldown
            .until()
            .and_then(|until| {
                SystemTime::now().checked_add(until.saturating_duration_since(Instant::now()))
            })
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .and_then(|duration| u64::try_from(duration.as_millis()).ok());
        FastModeHandoff {
            preference: options.preference,
            turn_preference: options.turn_preference,
            cooldown_until_ms,
        }
    }

    pub(crate) fn restore_fast_mode(
        &self,
        carried: FastModeHandoff,
        wall_clock: SystemTime,
    ) -> Option<FastPreference> {
        if self.settings.fast_mode_disabled() || self.managed_fast_opt_in_required() {
            return None;
        }
        *self.fast_options.write().expect("fast mode options") = FastOptions {
            preference: carried.preference,
            print_opt_in: Some(carried.preference != FastPreference::Off),
            turn_preference: None,
        };
        if let Some(until) = carried
            .cooldown_until_ms
            .and_then(|millis| UNIX_EPOCH.checked_add(Duration::from_millis(millis)))
            .and_then(|expires| expires.duration_since(wall_clock).ok())
            .and_then(|remaining| Instant::now().checked_add(remaining))
        {
            self.fast_cooldown.pause_until(until);
        }
        carried.turn_preference
    }

    pub(crate) fn fast_mode_status(&self, provider: Backend) -> FastModeStatus {
        let disabled_reason =
            if provider != Backend::Anthropic || self.settings.cloud_fast_mode_unavailable() {
                Some("not_first_party")
            } else if self.settings.fast_mode_disabled_by_env() {
                Some("disabled_by_env")
            } else if self.settings.managed_fast_setting("fastMode") == Some(false)
                || self.managed_fast_opt_in_required()
            {
                Some("preference")
            } else {
                None
            };
        FastModeStatus {
            options: self.fast_options.clone(),
            cooldown: self.fast_cooldown.clone(),
            provider,
            disabled_reason,
            default_model_allowed: self
                .settings
                .allows_model(noa_code_anthropic::DEFAULT_MODEL),
            model_references: self
                .settings
                .model_behaviors()
                .into_iter()
                .filter_map(|(model, behavior)| Some((model, behavior.reference?)))
                .collect(),
        }
    }

    pub(crate) fn fast_preference(&self) -> FastPreference {
        self.fast_options
            .read()
            .expect("fast mode options")
            .preference
    }

    pub(crate) fn fast_mode_for(&self, backend: Backend, model: &str) -> bool {
        let model =
            self.settings
                .request_model(backend, model, self.settings.permissions.planning());
        self.fast_preference()
            .applies(backend, self.settings.model_behavior_reference(&model))
    }

    pub(crate) fn fast_indicator(&self, backend: Backend, model: &str) -> Option<FastModeCooldown> {
        self.fast_mode_for(backend, model)
            .then(|| self.fast_cooldown.clone())
    }

    pub(super) fn fast_preference_for_turn(&self, backend: Backend, model: &str) -> FastPreference {
        if self.fast_mode_for(backend, model) {
            self.fast_preference()
        } else {
            FastPreference::Off
        }
    }

    pub(crate) fn begin_fast_mode_turn(
        &self,
        backend: Backend,
        model: &str,
        resumed: Option<FastPreference>,
    ) {
        let preference = resumed.unwrap_or_else(|| self.fast_preference_for_turn(backend, model));
        self.fast_options
            .write()
            .expect("fast mode options")
            .turn_preference = Some(preference);
    }

    pub(crate) fn running_fast_preference(&self) -> FastPreference {
        self.fast_options
            .read()
            .expect("fast mode options")
            .turn_preference
            .expect("model turn started")
    }

    pub(super) fn fast_command(
        &self,
        argument: &str,
        environment: Environment,
        current: &SelectedModel,
    ) -> io::Result<Action> {
        if current.backend != Backend::Anthropic || self.settings.cloud_fast_mode_unavailable() {
            return notice("Fast mode is not available on this provider.");
        }
        let settings = self.settings;
        let print = matches!(environment, Environment::Print);
        if settings.managed_fast_setting("fastMode") == Some(false)
            || print && self.managed_fast_opt_in_required()
        {
            return notice("Fast mode has been disabled by your organization.");
        }
        if settings.fast_mode_disabled() {
            return notice("Fast mode is disabled for this session.");
        }
        let model = settings.request_model(current.backend, &current.model, false);
        let reference = settings.model_behavior_reference(&model);
        let enabled = match argument {
            "on" => true,
            "off" => false,
            "" if print => !self.fast_preference().applies(current.backend, reference),
            "" if matches!(environment, Environment::Rich) => {
                let enabled = self.fast_preference().applies(current.backend, reference);
                let Some(wanted) = tui::select_fast_mode(enabled, &self.fast_cooldown)? else {
                    return notice("Fast mode unchanged.");
                };
                wanted
            }
            "" => return notice("Usage: /fast <on|off>"),
            _ => {
                return Ok(Action::Notice(format!(
                    "Unknown argument \"{}\". Use: /fast [on|off]",
                    tui::safe_text(argument)
                )));
            }
        };
        if enabled
            && print
            && self
                .fast_options
                .read()
                .expect("fast mode options")
                .print_opt_in
                != Some(true)
        {
            return notice("Fast mode unavailable: Fast mode is not available in the Agent SDK");
        }
        let mut replacement = None;
        let mut message = if enabled {
            "Fast mode ON"
        } else {
            "Fast mode OFF"
        }
        .to_owned();
        let preference = if enabled {
            if !supports_fast_mode(reference) {
                let model =
                    match self.resolve_model(current.backend, noa_code_anthropic::DEFAULT_MODEL) {
                        Ok(model) => model,
                        Err((_, text)) => return Ok(Action::Notice(text)),
                    };
                message.push_str(&format!(" · Switched to {}", tui::safe_text(&model)));
                replacement = Some(model);
            }
            FastPreference::for_model(
                replacement
                    .as_deref()
                    .map_or(reference, |model| settings.model_behavior_reference(model)),
            )
        } else {
            FastPreference::Off
        };
        if print {
            message.push_str(" (this session only)");
        }
        let effective_effort = replacement.as_deref().map_or_else(
            || current.effort.clone(),
            |model| self.effective_effort(current.backend, model, None, "high"),
        );
        Ok(Action::Change(Choice {
            requested_model: None,
            model: replacement,
            effective_effort,
            effort: None,
            saved_model: None,
            save_effort: false,
            fast_mode: Some((preference, !print)),
            message,
        }))
    }
}
