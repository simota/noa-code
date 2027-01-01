use std::io;
use std::path::Path;
use std::sync::Arc;

use noa_code_anthropic::strip_extended_context_suffix;
use serde_json::Value;

use super::Settings;
use super::environment::enabled_switch;
use super::local::update_settings_file;
use super::model_catalog::{KNOWN_ANTHROPIC_MODELS, model_id};

#[derive(Default)]
pub(super) enum SessionAdvisor {
    #[default]
    Configured,
    Selected(Option<String>),
}

impl SessionAdvisor {
    fn model(&self, configured: &Option<String>) -> Option<String> {
        match self {
            Self::Configured => configured.clone(),
            Self::Selected(model) => model.clone(),
        }
    }
}

impl Settings {
    fn switched_on(&self, key: &str) -> bool {
        self.model_environment(key)
            .is_some_and(|value| enabled_switch(&value))
    }

    pub(crate) fn experimental_betas_disabled(&self) -> bool {
        self.switched_on("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
    }

    pub(crate) fn advisor_disabled(&self) -> bool {
        self.switched_on("CLAUDE_CODE_DISABLE_ADVISOR_TOOL") || self.experimental_betas_disabled()
    }

    pub(crate) fn advisor_model(&self) -> Result<Option<String>, String> {
        match &*self.session_advisor.read().expect("session advisor") {
            SessionAdvisor::Configured => self.configured_advisor_model(),
            SessionAdvisor::Selected(model) => Ok(model.clone()),
        }
    }

    pub(crate) fn advisor_reader(&self) -> noa_code_anthropic::AdvisorReader {
        let configured = self.configured_advisor_model().ok().flatten();
        let settings = self.clone();
        Arc::new(move |pending| {
            if settings.advisor_disabled() {
                return None;
            }
            match pending {
                Some(model) => settings.resolve_advisor_model(model).ok(),
                None => settings
                    .session_advisor
                    .read()
                    .expect("session advisor")
                    .model(&configured),
            }
        })
    }

    pub(crate) fn set_session_advisor(&self, model: Option<String>) {
        *self.session_advisor.write().expect("session advisor") = SessionAdvisor::Selected(model);
    }

    fn configured_advisor_model(&self) -> Result<Option<String>, String> {
        if self.advisor_disabled() {
            return Ok(None);
        }
        let flag = self.flag_advisor_model.as_deref();
        let configured = flag.or_else(|| {
            self.layers
                .iter()
                .rev()
                .find_map(|layer| layer.get("advisorModel").and_then(Value::as_str))
        });
        let Some(name) = configured.map(str::trim) else {
            return Ok(None);
        };
        match self.resolve_advisor_model(name) {
            Ok(model) => Ok(Some(model)),
            Err(error) if flag.is_some() => Err(error),
            Err(_) => Ok(None),
        }
    }

    pub(crate) fn resolve_advisor_model(&self, name: &str) -> Result<String, String> {
        let model = match name {
            "fable" | "opus" | "sonnet" => model_id(name.into()),
            _ => name.into(),
        };
        if !noa_code_anthropic::advisor_rank(&model).is_some_and(|rank| rank > 0) {
            return Err(format!(
                "Model {name:?} cannot act as an advisor. Use fable, opus, sonnet, or a supported model ID."
            ));
        }
        if !self.allows_model(&model) {
            return Err(format!(
                "Advisor model {model:?} is excluded by the active model settings."
            ));
        }
        Ok(strip_extended_context_suffix(&model)
            .unwrap_or(&model)
            .to_owned())
    }

    pub(crate) fn advisor_models(&self) -> impl Iterator<Item = &'static str> {
        KNOWN_ANTHROPIC_MODELS.iter().copied().filter(|model| {
            noa_code_anthropic::advisor_rank(model).is_some_and(|rank| rank > 0)
                && self.allows_model(model)
        })
    }

    pub(crate) fn save_advisor_model(&self, user: &Path, model: Option<&str>) -> io::Result<()> {
        let layer = update_settings_file(user, "settings.json", |object| {
            if let Some(model) = model {
                object.insert("advisorModel".into(), Value::String(model.into()));
            } else {
                object.remove("advisorModel");
            }
            Ok(object.clone())
        })?;
        self.directories
            .config_files
            .saved(&user.join("settings.json"), &layer, &["advisorModel"]);
        Ok(())
    }
}
