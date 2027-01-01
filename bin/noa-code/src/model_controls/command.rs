use super::*;

#[derive(Clone, Copy)]
pub enum Command<'a> {
    Model(&'a str),
    ModelChoice(&'a tui::SettingChoice),
    ConfigureModel(Option<&'a str>),
    Advisor(&'a str),
    Effort(&'a str),
    Fast(&'a str),
    AutoCompact(&'a str),
}

impl<'a> Command<'a> {
    pub fn configure_model(argument: Option<&'a str>) -> Self {
        Self::ConfigureModel(argument)
    }

    pub fn parse(text: &'a str) -> Option<Self> {
        match tui::split_command(text) {
            ("/model", name) => Some(Self::Model(name)),
            ("/advisor", name) => Some(Self::Advisor(name)),
            ("/effort", level) => Some(Self::Effort(level)),
            ("/fast", mode) => Some(Self::Fast(mode)),
            ("/autocompact", window) => Some(Self::AutoCompact(window)),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Model(_) | Self::ModelChoice(_) => "model",
            Self::Advisor(_) => "advisor",
            Self::ConfigureModel(_) => "config",
            Self::Effort(_) => "effort",
            Self::Fast(_) => "fast",
            Self::AutoCompact(_) => "autocompact",
        }
    }

    pub(crate) fn while_working(self) -> bool {
        matches!(self, Self::Model(_) | Self::Effort(_) | Self::Fast(_))
    }

    pub(crate) fn attached(self) -> bool {
        matches!(self, Self::Model(name) | Self::Effort(name) if !name.is_empty())
    }
}

#[derive(Clone, Copy)]
pub enum Environment {
    Print,
    Plain,
    Rich,
}

impl Environment {
    pub(crate) fn for_screen(rich: bool) -> Self {
        if rich { Self::Rich } else { Self::Plain }
    }
}

pub struct Choice {
    pub model: Option<String>,
    pub(super) requested_model: Option<String>,
    pub effort: Option<String>,
    pub effective_effort: String,
    pub(super) saved_model: Option<String>,
    pub(super) save_effort: bool,
    pub(super) fast_mode: Option<(FastPreference, bool)>,
    pub(super) message: String,
}

pub enum Action {
    Notice(String),
    Change(Choice),
    AutoCompact(CompactionWindow),
}

impl<'a> Controls<'a> {
    pub fn command(
        &self,
        command: Command<'_>,
        environment: Environment,
        current: &SelectedModel,
    ) -> io::Result<Action> {
        let persistent = !matches!(environment, Environment::Print);
        match command {
            Command::ConfigureModel(Some(name)) => Ok(self.configure_model(current, name)),
            Command::ConfigureModel(None) => self.command(Command::Model(""), environment, current),
            Command::Advisor(argument) => self.advisor_command(argument, environment, current),
            Command::Fast(argument) => self.fast_command(argument, environment, current),
            Command::AutoCompact(_) if current.backend != Backend::Anthropic => {
                notice("/autocompact is available with the Anthropic provider.")
            }
            Command::AutoCompact(_) if !self.compaction.enabled(self.settings) => {
                notice("Automatic compaction is disabled for this session.")
            }
            Command::AutoCompact(argument) => {
                self.auto_compact_command(argument, environment, current)
            }
            Command::Model("") if !persistent => Ok(Action::Notice(format!(
                "Current model: `{}`\nUsage: /model <name>",
                tui::safe_text(&current.model)
            ))),
            Command::Model(argument) => {
                let choice = if argument.is_empty() {
                    let picker = self.model_picker(current);
                    tui::select_model_setting(
                        "Model",
                        &picker,
                        matches!(environment, Environment::Rich),
                    )?
                } else {
                    Some(tui::SettingChoice {
                        value: argument.to_owned(),
                        save: persistent,
                        effort: None,
                    })
                };
                Ok(choice.as_ref().map_or_else(
                    || Action::Notice("Model unchanged.".into()),
                    |choice| self.model_choice(current, choice),
                ))
            }
            Command::ModelChoice(choice) => Ok(self.model_choice(current, choice)),
            Command::Effort("status") => Ok(Action::Notice(format!(
                "Effort level: {}",
                tui::safe_text(&current.effort)
            ))),
            Command::Effort("") if !persistent => {
                notice("Usage: /effort <low|medium|high|xhigh|max|auto|ultracode [on|off]>")
            }
            Command::Effort(argument) => {
                self.effort_command(argument, persistent, environment, current)
            }
        }
    }

    fn auto_compact_command(
        &self,
        argument: &str,
        environment: Environment,
        current: &SelectedModel,
    ) -> io::Result<Action> {
        let model = self.settings.request_model(
            current.backend,
            &current.model,
            self.settings.permissions.planning(),
        );
        let effective = self.auto_compaction(&model);
        if self.settings.environment_compaction_window().is_some() {
            return Ok(Action::Notice(format!(
                "CLAUDE_CODE_AUTO_COMPACT_WINDOW sets the effective window to {} tokens (trigger: {}).",
                effective.window, effective.trigger,
            )));
        }
        let entered;
        let argument = if argument.is_empty() {
            let report = format!(
                "Auto-compact window for {}: {} tokens\nCompaction trigger: {} input tokens",
                tui::safe_text(&model),
                effective.window,
                effective.trigger
            );
            if !matches!(environment, Environment::Rich) {
                return Ok(Action::Notice(format!(
                    "{report}\nUse /autocompact <tokens|auto> to change the window."
                )));
            }
            println!("{report}\nEnter a token count or auto. Press Esc to cancel.");
            entered = tui::read_dialog()?;
            let Some(value) = entered.as_deref().filter(|value| !value.trim().is_empty()) else {
                return notice("Auto-compact window unchanged.");
            };
            value
        } else {
            argument
        };
        match argument.parse() {
            Ok(window) => Ok(Action::AutoCompact(window)),
            Err(error) => Ok(Action::Notice(format!(
                "Invalid auto-compact window: {error}."
            ))),
        }
    }

    fn effort_command(
        &self,
        argument: &str,
        persistent: bool,
        environment: Environment,
        current: &SelectedModel,
    ) -> io::Result<Action> {
        if let ("ultracode", operation) = tui::split_command(argument) {
            return Ok(Action::Notice(self.ultracode_command(operation, current)));
        }
        let model = self
            .settings
            .request_model(current.backend, &current.model, false);
        let behavior = self.settings.model_behavior(&model);
        if current.backend == Backend::Anthropic && behavior.supports_effort() == Some(false) {
            return notice("Effort is unavailable for this model.");
        }
        let choice = if argument.is_empty() {
            let options = ["auto"]
                .into_iter()
                .filter(|_| !tui::screen_reader::enabled())
                .chain(EFFORTS)
                .filter(|level| behavior.clamp_effort(level) == *level)
                .map(|level| (level.to_owned(), None))
                .collect::<Vec<_>>();
            let position = options
                .iter()
                .position(|(level, _)| level == &current.effort)
                .unwrap_or_else(|| {
                    if tui::screen_reader::enabled() {
                        options.len()
                    } else {
                        0
                    }
                });
            tui::select_model_setting(
                "Effort",
                &ModelPicker {
                    current: options
                        .iter()
                        .position(|(level, _)| level == &current.effort),
                    options,
                    selected: position,
                    ..ModelPicker::default()
                },
                matches!(environment, Environment::Rich),
            )?
        } else {
            Some(tui::SettingChoice {
                value: argument.to_owned(),
                save: persistent,
                effort: None,
            })
        };
        let Some(tui::SettingChoice {
            value: effort,
            save,
            ..
        }) = choice
        else {
            return notice("Effort unchanged.");
        };
        if !EFFORTS.contains(&effort.as_str()) && effort != "auto" {
            return Ok(Action::Notice(format!(
                "Unknown effort level {}. Use low, medium, high, xhigh, max, or auto.",
                tui::safe_text(&effort),
            )));
        }
        let effective_effort =
            self.effective_effort(current.backend, &current.model, Some(&effort), "high");
        let save = save && current.backend == Backend::Anthropic && effort != "max";
        let mut message = format!(
            "Set effort level to {effort}{}",
            if save { "" } else { " (this session only)" }
        );
        if effort != effective_effort {
            message.push_str(&format!(" · Effective effort {effective_effort}"));
        }
        Ok(Action::Change(Choice {
            model: None,
            requested_model: None,
            effective_effort,
            effort: Some(effort),
            saved_model: None,
            save_effort: save,
            fast_mode: None,
            message,
        }))
    }
}

pub(super) fn notice(text: &str) -> io::Result<Action> {
    Ok(Action::Notice(text.into()))
}
