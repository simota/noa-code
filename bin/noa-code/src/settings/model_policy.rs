use std::collections::{BTreeMap, BTreeSet};
use std::io;

use noa_code_anthropic::strip_extended_context_suffix;
use serde_json::{Map, Value};

use crate::tui;

use super::Settings;
use super::model_catalog::{
    canonical_id, claude_release, claude_release_id, family_alias, known_anthropic_model_id,
    model_id_family,
};
use super::session_model::family_model_environment;

#[derive(Clone, Default)]
pub(super) struct ModelPolicy {
    pub(super) models: Option<Vec<String>>,
    denied: Vec<String>,
    pub(super) exact: bool,
    pub(super) managed: bool,
    pub(super) enforce_default: bool,
}

impl ModelPolicy {
    pub(super) fn from_layers(
        unmanaged: &[Map<String, Value>],
        managed: &[Map<String, Value>],
    ) -> Self {
        let managed_models = managed
            .iter()
            .rev()
            .find_map(|layer| layer.get("availableModels").and_then(Value::as_array));
        let lists: Vec<_> = match managed_models {
            Some(list) => vec![list],
            None => unmanaged
                .iter()
                .filter_map(|layer| layer.get("availableModels").and_then(Value::as_array))
                .collect(),
        };
        let mut seen = BTreeSet::new();
        let models = (!lists.is_empty()).then(|| {
            lists
                .iter()
                .flat_map(|list| list.iter())
                .filter_map(Value::as_str)
                .map(|model| strip_extended_context_suffix(model).unwrap_or(model))
                .filter(|model| {
                    !model.trim().is_empty()
                        && !matches!(*model, "default" | "best" | "opusplan")
                        && seen.insert(*model)
                })
                .map(str::to_owned)
                .collect()
        });
        let denied = managed
            .iter()
            .filter_map(|layer| layer.get("deniedModels").and_then(Value::as_array))
            .flatten()
            .filter_map(Value::as_str)
            .map(|model| strip_extended_context_suffix(model).unwrap_or(model))
            .filter(|model| {
                !model.trim().is_empty() && !matches!(*model, "default" | "best" | "opusplan")
            })
            .map(str::to_owned)
            .collect();
        let exact = managed
            .iter()
            .rev()
            .find_map(
                |layer| match layer.get("availableModelsMatch").and_then(Value::as_str) {
                    Some("exact") => Some(true),
                    Some("prefix") => Some(false),
                    _ => None,
                },
            )
            .unwrap_or(false);
        let enforce_default = if managed.is_empty() {
            unmanaged
        } else {
            managed
        }
        .iter()
        .rev()
        .find_map(|layer| layer.get("enforceAvailableModels").and_then(Value::as_bool))
        .unwrap_or(false);
        Self {
            models,
            denied,
            exact,
            managed: managed_models.is_some(),
            enforce_default,
        }
    }
}

pub(super) fn remove_managed_model_pins(layer: &mut Map<String, Value>) {
    for key in ["model", "modelOverrides", "fallbackModel", "modelPicker"] {
        layer.remove(key);
    }
}

pub(super) fn collect_model_overrides(
    layers: &[Map<String, Value>],
) -> Option<BTreeMap<String, String>> {
    let mut configured = layers
        .iter()
        .filter_map(|layer| layer.get("modelOverrides").and_then(Value::as_object))
        .peekable();
    configured.peek()?;
    Some(
        configured
            .flatten()
            .filter(|(id, _)| known_anthropic_model_id(id))
            .filter_map(|(id, value)| {
                let target = value.as_str().filter(|target| !target.trim().is_empty())?;
                Some((id.clone(), target.to_owned()))
            })
            .collect(),
    )
}

pub(super) fn model_preferences<'a>(
    object: &'a mut Map<String, Value>,
    model: &str,
) -> io::Result<&'a mut Map<String, Value>> {
    object
        .entry("modelSettings")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| io::Error::other("expected a modelSettings object"))?
        .entry(canonical_id(model))
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| io::Error::other("expected a model settings object"))
}

pub(super) fn rank(setting: Option<&Value>, permitted: &[&str]) -> Option<usize> {
    let level = setting?.as_str()?;
    permitted.iter().position(|&candidate| candidate == level)
}

pub(crate) fn model_restriction_message(requested: &str, effective: &str) -> String {
    format!(
        "Model \"{}\" is restricted by your organization's settings. Using {} instead.",
        tui::safe_text(requested),
        tui::safe_text(effective),
    )
}

pub(crate) fn report_model_restriction(requested: &str, effective: &str) {
    eprintln!("{}", model_restriction_message(requested, effective));
}

fn model_id_matches(entry: &str, model: &str, exact: bool) -> bool {
    let model = strip_extended_context_suffix(model).unwrap_or(model);
    if exact {
        return entry == canonical_id(model) || entry == model;
    }
    entry == model
        || (entry.starts_with("claude-") || model_id_family(entry).is_some())
            && model
                .strip_prefix(entry)
                .is_some_and(|suffix| suffix.starts_with('-'))
}

fn denied_model_matches(entry: &str, model: &str) -> bool {
    if family_model_environment(entry).is_some() {
        return family_alias(model).or_else(|| model_id_family(model)) == Some(entry);
    }
    if entry == model {
        return true;
    }
    let (Some(entry), Some(model)) = (claude_release_id(entry), claude_release_id(model)) else {
        return false;
    };
    if entry == model {
        return true;
    }
    let (Some((family, major, minor)), Some((model_family, model_major, model_minor))) =
        (claude_release(entry), claude_release(model))
    else {
        return false;
    };
    family == model_family
        && major == model_major
        && minor.is_none_or(|minor| minor == model_minor.unwrap_or(0))
}

impl Settings {
    pub fn allows_model(&self, model: &str) -> bool {
        if self.denies_model(model) {
            return false;
        }
        let Some(allowed) = &self.model_policy.models else {
            return true;
        };
        let model = strip_extended_context_suffix(model).unwrap_or(model);
        let family = self.model_family(model);
        let narrowed = family.is_some_and(|family| {
            allowed
                .iter()
                .any(|entry| self.model_family(entry) == Some(family))
        });
        let source = self.model_override_source(model);
        let target = self.model_overrides.get(model).map(String::as_str);
        allowed.iter().any(|entry| {
            let entry = strip_extended_context_suffix(entry).unwrap_or(entry);
            if family_model_environment(entry).is_some() {
                family == Some(entry) && !narrowed
            } else {
                [Some(model), source, target]
                    .into_iter()
                    .flatten()
                    .any(|id| model_id_matches(entry, id, self.model_policy.exact))
            }
        })
    }

    pub(crate) fn denies_model(&self, model: &str) -> bool {
        let model = strip_extended_context_suffix(model).unwrap_or(model);
        self.model_policy.denied.iter().any(|entry| {
            let matches = |id| {
                denied_model_matches(entry, id)
                    || family_model_environment(entry).is_some()
                        && self.pinned_main_model(entry).as_deref().is_some_and(|pin| {
                            strip_extended_context_suffix(pin).unwrap_or(pin) == id
                        })
            };
            matches(model)
                || self.model_overrides.iter().any(|(source, target)| {
                    let target = strip_extended_context_suffix(target).unwrap_or(target);
                    (model == target && matches(source)) || (model == source && matches(target))
                })
        })
    }
}
