use super::*;

fn thinking_budget(tokens: f64) -> u32 {
    if tokens == 0.0 {
        0
    } else {
        tokens.clamp(1.0, f64::from(u32::MAX)) as u32
    }
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum LaunchThinking {
    Adaptive,
    Enabled,
    Disabled,
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum LaunchThinkingDisplay {
    Summarized,
    Omitted,
    Highlights,
}

impl From<LaunchThinkingDisplay> for ThinkingDisplay {
    fn from(display: LaunchThinkingDisplay) -> Self {
        match display {
            LaunchThinkingDisplay::Summarized => Self::Summarized,
            LaunchThinkingDisplay::Omitted => Self::Omitted,
            LaunchThinkingDisplay::Highlights => Self::Highlights,
        }
    }
}

impl<'a> Controls<'a> {
    pub fn with_thinking(
        mut self,
        mode: Option<LaunchThinking>,
        budget: Option<i64>,
        display: Option<LaunchThinkingDisplay>,
    ) -> Self {
        if let Some(budget) = budget {
            self.launch_thinking.budget = Some(thinking_budget(budget as f64));
            self.launch_thinking.mode = ThinkingMode::Auto;
        }
        if let Some(mode) = mode {
            self.launch_thinking.mode = match mode {
                LaunchThinking::Adaptive => ThinkingMode::Adaptive,
                LaunchThinking::Enabled => ThinkingMode::Enabled,
                LaunchThinking::Disabled => ThinkingMode::Disabled,
            };
        }
        if let Some(display) = display {
            self.launch_thinking.display = Some(display.into());
        }
        self.thinking.set(self.launch_thinking);
        self
    }

    pub fn thinking(&self) -> ThinkingConfig {
        let mut config = self.thinking.get();
        match self.session_thinking.get() {
            None => self.settings.apply_thinking_preference(config),
            Some(false) => {
                config.mode = ThinkingMode::Disabled;
                config
            }
            Some(true) => {
                if !config.enabled() {
                    config.mode = ThinkingMode::Auto;
                    config.budget = config.budget.filter(|&budget| budget > 0);
                }
                config
            }
        }
    }

    pub fn launch_thinking(&self) -> ThinkingConfig {
        self.launch_thinking
    }

    pub fn thinking_lock(&self, provider: Backend, model: Option<&str>) -> Option<&'static str> {
        if provider != Backend::Anthropic {
            return Some("Thinking mode controls are available with Anthropic.");
        }
        if let Some(model) = model {
            let model =
                self.settings
                    .request_model(provider, model, self.settings.permissions.planning());
            let behavior = self.settings.model_behavior(&model);
            if behavior.supports("thinking") == Some(false) {
                return Some("Thinking is unavailable for this model.");
            }
            if thinking_required(behavior.reference_model(&model)) {
                return Some("Thinking can't be turned off for this model.");
            }
        }
        self.thinking
            .get()
            .omit
            .then_some("Disabled by CLAUDE_CODE_DISABLE_THINKING.")
    }

    pub fn set_session_thinking(&self, enabled: bool) {
        self.session_thinking.set(Some(enabled));
    }

    pub fn select_sdk_thinking(&self, request: &Value) -> Result<bool, String> {
        let invalid = || {
            "set_max_thinking_tokens: max_thinking_tokens must be an integer or null and thinking_display must be \"summarized\", \"omitted\", \"highlights\", or null".to_owned()
        };
        let before = self.thinking.get();
        let mut next = before;
        match request.get("max_thinking_tokens") {
            None => {}
            Some(Value::Null) => {
                next.mode = self.launch_thinking.mode;
                next.budget = self.launch_thinking.budget;
            }
            Some(value) => {
                let value = value
                    .as_f64()
                    .filter(|number| number.fract() == 0.0)
                    .ok_or_else(invalid)?;
                next.mode = if value == 0.0 {
                    ThinkingMode::Disabled
                } else {
                    ThinkingMode::Enabled
                };
                next.budget = Some(thinking_budget(value));
            }
        }
        next.display = match request.get("thinking_display") {
            None => before.display,
            Some(Value::Null) => None,
            Some(Value::String(value)) => match value.as_str() {
                "summarized" => Some(ThinkingDisplay::Summarized),
                "omitted" => Some(ThinkingDisplay::Omitted),
                "highlights" => Some(ThinkingDisplay::Highlights),
                _ => return Err(invalid()),
            },
            _ => return Err(invalid()),
        };
        self.thinking.set(next);
        Ok(next != before)
    }
}
