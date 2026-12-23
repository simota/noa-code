use std::io;
use std::path::Path;

use serde_json::Value;

use super::local::update_settings_file;
use super::{
    DISABLE_ADAPTIVE_THINKING, DISABLE_THINKING, MAX_THINKING_TOKENS, SHOW_THINKING_SUMMARIES,
    Settings, THINKING_ENABLED,
};

impl Settings {
    pub fn thinking_config(&self) -> noa_code_anthropic::ThinkingConfig {
        use noa_code_anthropic::{ThinkingConfig, ThinkingDisplay, ThinkingMode};

        let budget = self
            .model_environment(MAX_THINKING_TOKENS)
            .and_then(|value| value.trim().parse::<i64>().ok())
            .map(|tokens| tokens.clamp(0, i64::from(u32::MAX)) as u32);
        let show = self
            .layers
            .iter()
            .rev()
            .find_map(|layer| layer.get(SHOW_THINKING_SUMMARIES).and_then(Value::as_bool));
        ThinkingConfig {
            mode: ThinkingMode::Auto,
            budget,
            display: show
                .filter(|enabled| *enabled)
                .map(|_| ThinkingDisplay::Summarized),
            omit: self.model_environment(DISABLE_THINKING).as_deref() == Some("1"),
            fixed_legacy: self.model_environment(DISABLE_ADAPTIVE_THINKING).as_deref() == Some("1"),
        }
    }

    pub fn thinking_preference(&self) -> (bool, bool) {
        let (enabled, overridden) = self.boolean_preference(THINKING_ENABLED);
        if overridden {
            return (enabled, true);
        }
        let personal = self.personal_thinking.read().expect("thinking preference");
        (personal.unwrap_or(enabled), false)
    }

    pub fn apply_thinking_preference(
        &self,
        mut config: noa_code_anthropic::ThinkingConfig,
    ) -> noa_code_anthropic::ThinkingConfig {
        use noa_code_anthropic::ThinkingMode;
        if config.mode == ThinkingMode::Auto
            && config.budget.is_none()
            && !self.thinking_preference().0
        {
            config.mode = ThinkingMode::Disabled;
        }
        config
    }

    pub fn save_thinking(&self, user: &Path, enabled: bool, use_personal: bool) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(THINKING_ENABLED.into(), Value::Bool(enabled));
            Ok(())
        })?;
        if use_personal {
            *self.personal_thinking.write().expect("thinking preference") = Some(enabled);
        }
        Ok(())
    }
}
