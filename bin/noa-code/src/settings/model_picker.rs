use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use noa_code_anthropic::{ModelBehavior, strip_extended_context_suffix};
use serde_json::Value;

use super::directory::DirectorySettings;
use super::local::update_settings_file;
use super::model_catalog::{
    known_anthropic_model_id, known_model_behavior, model_effort_default, model_id_family,
};
use super::model_policy::model_preferences;
use super::{CUSTOM_MODEL_OPTION, MODEL_CAPABILITY_ENV, Settings};

impl Settings {
    pub fn configured_models(&self) -> impl Iterator<Item = &str> {
        self.model_policy
            .models
            .iter()
            .flatten()
            .map(String::as_str)
    }

    pub(super) fn model_family<'a>(&'a self, model: &'a str) -> Option<&'a str> {
        model_id_family(self.model_override_source(model).unwrap_or(model))
    }

    fn model_picker_configuration(&self) -> Option<&Value> {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("modelPicker"))
    }

    pub(crate) fn replaces_builtin_model_picker(&self) -> bool {
        self.model_picker_configuration()
            .and_then(|picker| picker.get("replaceBuiltInOptions"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    pub(crate) fn configured_model_picker_rows(&self) -> impl Iterator<Item = &Value> {
        self.model_picker_configuration()
            .and_then(|picker| picker.get("options"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    }

    pub(crate) fn custom_model_option(&self) -> Option<String> {
        self.model_environment(CUSTOM_MODEL_OPTION)
            .filter(|model| !model.trim().is_empty())
    }

    pub(crate) fn is_custom_model_option(&self, model: &str) -> bool {
        self.custom_model_option().as_deref() == Some(model)
    }

    pub(crate) fn model_overrides(&self) -> &BTreeMap<String, String> {
        &self.model_overrides
    }

    pub(crate) fn model_override_source(&self, model: &str) -> Option<&str> {
        let model = strip_extended_context_suffix(model).unwrap_or(model);
        if known_anthropic_model_id(model) {
            return None;
        }
        self.model_overrides.iter().find_map(|(id, target)| {
            (strip_extended_context_suffix(target).unwrap_or(target) == model)
                .then_some(id.as_str())
        })
    }

    pub(crate) fn model_behavior_reference<'a>(&'a self, model: &'a str) -> &'a str {
        self.configured_model_picker_rows()
            .find(|row| row["model"].as_str() == Some(model))
            .or_else(|| {
                let base = strip_extended_context_suffix(model)?;
                self.configured_model_picker_rows()
                    .find(|row| row["model"].as_str() == Some(base))
            })
            .and_then(|row| row["behavesAs"].as_str())
            .filter(|reference| known_model_behavior(reference))
            .or_else(|| self.model_override_source(model))
            .unwrap_or(model)
    }

    pub(crate) fn model_behavior(&self, model: &str) -> ModelBehavior {
        let reference = self.model_behavior_reference(model);
        let supported_capabilities = MODEL_CAPABILITY_ENV
            .iter()
            .rev()
            .find_map(|variable| {
                (self.model_environment(variable).as_deref() == Some(model))
                    .then(|| self.model_environment(&format!("{variable}_SUPPORTED_CAPABILITIES")))
                    .flatten()
            })
            .or_else(|| {
                (self.is_custom_model_option(model) && !known_model_behavior(reference))
                    .then(String::new)
            });
        ModelBehavior {
            reference: (reference != model).then(|| reference.to_owned()),
            supported_capabilities,
        }
    }

    pub(crate) fn model_behaviors(&self) -> BTreeMap<String, ModelBehavior> {
        self.configured_model_picker_rows()
            .filter_map(|row| row["model"].as_str().map(str::to_owned))
            .chain(
                MODEL_CAPABILITY_ENV
                    .iter()
                    .filter_map(|key| self.model_environment(key)),
            )
            .chain(self.model_overrides.values().cloned())
            .filter_map(|model| {
                let behavior = self.model_behavior(&model);
                (behavior != ModelBehavior::default()).then_some((model, behavior))
            })
            .collect()
    }

    pub(crate) fn default_model_effort(&self, model: &str, fallback: &str) -> String {
        model_effort_default(self.model_behavior_reference(model), fallback)
    }

    pub fn save_model_choice(
        directories: &DirectorySettings,
        user: &Path,
        model: Option<&str>,
        effort: Option<(&str, &str)>,
    ) -> io::Result<()> {
        let layer = update_settings_file(user, "settings.json", |object| {
            if model == Some("default") {
                object.remove("model");
            } else if let Some(model) = model {
                object.insert("model".into(), Value::String(model.into()));
            }
            if let Some((model, level)) = effort {
                let entry = model_preferences(object, model)?;
                if level == "auto" {
                    entry.remove("effortLevel");
                } else {
                    entry.insert("effortLevel".into(), Value::String(level.into()));
                }
            }
            Ok(object.clone())
        })?;
        directories.config_files.saved(
            &user.join("settings.json"),
            &layer,
            &["model", "modelSettings"],
        );
        Ok(())
    }
}
