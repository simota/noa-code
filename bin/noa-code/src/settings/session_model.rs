use noa_code_anthropic::strip_extended_context_suffix;
use serde_json::Value;

use crate::providers::{Backend, requires_explicit_model};
use crate::tui;

use super::context_window::ContextCapability;
use super::model_catalog::{family_alias, is_opus_plan, model_id};
use super::model_policy::report_model_restriction;
use super::{DISABLE_LEGACY_MODEL_REMAP, Settings};

pub(super) fn family_model_environment(alias: &str) -> Option<&'static str> {
    match alias {
        "opus" => Some("ANTHROPIC_DEFAULT_OPUS_MODEL"),
        "sonnet" => Some("ANTHROPIC_DEFAULT_SONNET_MODEL"),
        "haiku" => Some("ANTHROPIC_DEFAULT_HAIKU_MODEL"),
        "fable" => Some("ANTHROPIC_DEFAULT_FABLE_MODEL"),
        _ => None,
    }
}

impl Settings {
    pub fn model(&self) -> Result<Option<String>, String> {
        self.model_with_restriction(report_model_restriction)
    }

    pub(crate) fn model_with_restriction(
        &self,
        report: impl FnOnce(&str, &str),
    ) -> Result<Option<String>, String> {
        let environment = self.model_environment("ANTHROPIC_MODEL");
        if let Some(name) = environment.as_deref().or_else(|| self.configured_model()) {
            return self.launch_configured_model(name, None, report).map(Some);
        }
        let default = self.default_session_model()?;
        Ok((default != noa_code_anthropic::DEFAULT_MODEL
            || self.configured_default_model().is_some())
        .then_some(default))
    }

    pub(crate) fn unpinned_default_models(
        &self,
        requested: Option<&str>,
    ) -> Option<(String, String)> {
        let name = requested
            .map(str::to_owned)
            .or_else(|| self.model_environment("ANTHROPIC_MODEL"))
            .or_else(|| self.configured_model().map(str::to_owned));
        let family = match name.as_deref().map(str::trim) {
            None | Some("default") => "opus",
            Some(name) => family_alias(name)?,
        };
        if !matches!(family, "opus" | "sonnet")
            || self.pinned_main_model(family).is_some()
            || family == "opus" && self.configured_default_override().is_some()
        {
            return None;
        }
        Some((
            self.preferred_family_model(family),
            self.preferred_family_model("sonnet"),
        ))
    }

    pub(crate) fn model_from_personal_settings(&self) -> bool {
        self.personal_layer.is_some_and(|personal| {
            self.layers
                .iter()
                .rposition(|layer| layer.get("model").is_some_and(Value::is_string))
                == Some(personal)
        })
    }

    fn configured_model(&self) -> Option<&str> {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("model").and_then(Value::as_str))
    }

    fn launch_configured_model(
        &self,
        name: &str,
        resume_fallback: Option<&str>,
        report: impl FnOnce(&str, &str),
    ) -> Result<String, String> {
        if requires_explicit_model(name) {
            return Err(format!(
                "the configured model requires an explicit --model {}",
                tui::safe_text(name)
            ));
        }
        self.select_launch_model(
            name,
            || {
                resume_fallback
                    .map_or_else(|| self.default_session_model(), |model| Ok(model.into()))
            },
            report,
        )
    }

    pub(crate) fn resume_model(
        &self,
        saved: &str,
        requested: Option<&str>,
        report: impl FnOnce(&str, &str),
    ) -> Result<Option<String>, String> {
        if let Some(name) = requested {
            return self
                .select_launch_model(
                    name,
                    || match self.restore_configured_model(saved, |_, _| {})? {
                        Some(model) => Ok(model),
                        None if requires_explicit_model(saved) => self.default_session_model(),
                        None => Ok(saved.to_owned()),
                    },
                    report,
                )
                .map(Some);
        }
        self.restore_configured_model(saved, report)
    }

    fn restore_configured_model(
        &self,
        saved: &str,
        report: impl FnOnce(&str, &str),
    ) -> Result<Option<String>, String> {
        if let Some(name) = self.model_environment("ANTHROPIC_MODEL") {
            return self.launch_configured_model(&name, None, report).map(Some);
        }
        let resolved = self.request_model(Backend::Anthropic, saved, false);
        let saved_allowed = self.allows_model(&resolved)
            && (!is_opus_plan(saved) || self.opus_plan_models().is_some());
        let configured = self.configured_model();
        let family = self.model_family(&resolved);
        let configured_mode = match configured {
            Some("haiku") => matches!(family, Some("haiku" | "sonnet")),
            Some(model) if is_opus_plan(model) => matches!(family, Some("opus" | "sonnet")),
            _ => false,
        };
        let family_pinned = ["opus", "sonnet", "haiku", "fable"]
            .into_iter()
            .any(|family| self.pinned_main_model(family).is_some());
        if configured_mode || family_pinned || !saved_allowed {
            let resume_fallback =
                (saved_allowed && !requires_explicit_model(&resolved)).then_some(saved);
            return match configured {
                Some(name) => self.launch_configured_model(name, resume_fallback, report),
                None => self.default_session_model(),
            }
            .map(Some);
        }
        if configured.is_none() {
            return Ok(self.configured_default_override());
        }
        Ok(None)
    }

    pub(crate) fn launch_model(&self, name: &str) -> Result<String, String> {
        self.launch_model_with_restriction(name, report_model_restriction)
    }

    pub(crate) fn launch_model_with_restriction(
        &self,
        name: &str,
        report: impl FnOnce(&str, &str),
    ) -> Result<String, String> {
        self.select_launch_model(name, || self.default_session_model(), report)
    }

    fn select_launch_model(
        &self,
        name: &str,
        fallback: impl FnOnce() -> Result<String, String>,
        report: impl FnOnce(&str, &str),
    ) -> Result<String, String> {
        let name = name.trim();
        let lower = name.to_ascii_lowercase();
        let name = if !self.is_custom_model_option(name)
            && (family_alias(&lower).is_some() || is_opus_plan(&lower))
        {
            &lower
        } else {
            name
        };
        if name == "default" {
            return self.default_session_model();
        }
        let model = self.session_model_id(name);
        let opus_plan_blocked = is_opus_plan(&model)
            && !self.is_custom_model_option(&model)
            && self.opus_plan_models().is_none();
        let resolved = self.request_model(Backend::Anthropic, &model, false);
        if opus_plan_blocked || !self.allows_model(&resolved) {
            let fallback = fallback()?;
            let effective = self.request_model(Backend::Anthropic, &fallback, false);
            if opus_plan_blocked || effective != resolved {
                report(name, &effective);
            }
            return Ok(fallback);
        }
        if let Some(family) = family_alias(name)
            && self.with_context_suffix(
                self.preferred_family_model(family),
                strip_extended_context_suffix(name).is_some(),
            ) != resolved
        {
            report(name, &resolved);
        }
        Ok(model)
    }

    pub(crate) fn default_session_model(&self) -> Result<String, String> {
        let default = self
            .configured_default_model()
            .or_else(|| {
                crate::providers::cloud_gateway_default_model(&self.gateway_settings(), "opus")
            })
            .unwrap_or_else(|| noa_code_anthropic::DEFAULT_MODEL.into());
        let has_entries = self.configured_models().next().is_some();
        let enforce = self.model_policy.enforce_default && has_entries;
        let strict = self.model_policy.exact && self.model_policy.managed && has_entries;
        let denied = self.denies_model(&default);
        if !denied && (!(enforce || strict) || self.allows_model(&default)) {
            return Ok(default);
        }
        let first_allowed = || {
            self.configured_models()
                .map(|name| self.main_model_id(name))
                .find(|model| !requires_explicit_model(model) && self.allows_model(model))
        };
        let family_default = if enforce {
            None
        } else {
            let allows_default = |model: &str| {
                if has_entries {
                    self.allows_model(model)
                } else {
                    !self.denies_model(model)
                }
            };
            let family = self.model_family(&default).or_else(|| {
                ["opus", "sonnet", "haiku"]
                    .into_iter()
                    .find(|family| self.pinned_main_model(family).as_deref() == Some(&default))
            });
            [family, Some("sonnet"), Some("haiku")]
                .into_iter()
                .flatten()
                .filter(|family| *family != "fable")
                .find_map(|family| {
                    self.pinned_main_model(family)
                        .filter(|model| allows_default(model))
                        .or_else(|| self.newest_family_model(family, allows_default))
                })
        };
        family_default.or_else(first_allowed).ok_or_else(|| {
            let policy = if denied {
                "deniedModels"
            } else if enforce {
                "availableModels"
            } else {
                "availableModelsMatch=exact"
            };
            format!("No default model is permitted by {policy}.")
        })
    }

    fn configured_default_model(&self) -> Option<String> {
        self.configured_default_override().or_else(|| {
            self.pinned_main_model("opus")
                .filter(|model| self.denies_model(model) || self.allows_model(model))
                .map(|model| {
                    let extended = matches!(
                        self.context_capability(&model),
                        ContextCapability::Variant | ContextCapability::Unknown
                    );
                    self.with_context_suffix(model, extended)
                })
        })
    }

    fn configured_default_override(&self) -> Option<String> {
        if self.model_policy.enforce_default {
            return None;
        }
        self.model_environment("ANTHROPIC_DEFAULT_MODEL")
            .filter(|model| {
                !matches!(model.trim(), "" | "default" | "inherit" | "haiku")
                    && !is_opus_plan(model)
                    && !requires_explicit_model(model)
            })
            .map(|name| self.main_model_id(&name))
            .filter(|model| self.allows_model(model))
    }

    pub(super) fn preferred_family_model(&self, family: &str) -> String {
        self.pinned_main_model(family)
            .or_else(|| {
                crate::providers::cloud_gateway_default_model(&self.gateway_settings(), family)
            })
            .unwrap_or_else(|| model_id(family.into()))
    }

    pub fn session_model_id(&self, name: &str) -> String {
        if name == "haiku" || self.is_custom_model_option(name) {
            name.into()
        } else {
            self.main_model_id(name)
        }
    }

    pub fn same_haiku_selection(&self, first: &str, second: &str) -> bool {
        match (first, second) {
            ("haiku", model) | (model, "haiku") => model == self.main_model_id("haiku"),
            _ => false,
        }
    }

    pub fn main_model_id(&self, name: &str) -> String {
        if name == "default" {
            return self
                .default_session_model()
                .unwrap_or_else(|_| noa_code_anthropic::DEFAULT_MODEL.into());
        }
        let Some(family) = family_alias(name) else {
            return self.with_context_suffix(self.remap_legacy_opus(model_id(name.into())), false);
        };
        let choice = self.preferred_family_model(family);
        if self.allows_model(&choice) {
            self.with_context_suffix(choice, strip_extended_context_suffix(name).is_some())
        } else {
            self.allowed_family_model(name).unwrap_or_else(|| {
                self.with_context_suffix(choice, strip_extended_context_suffix(name).is_some())
            })
        }
    }

    fn remap_legacy_opus(&self, model: String) -> String {
        let base = strip_extended_context_suffix(&model).unwrap_or(&model);
        let legacy = [
            "claude-opus-4-0",
            "claude-opus-4-1",
            "claude-opus-4-20250514",
            "claude-opus-4-1-20250805",
        ];
        if !legacy.contains(&base)
            || self
                .model_environment(DISABLE_LEGACY_MODEL_REMAP)
                .as_deref()
                .and_then(noa_code_core::env::switch)
                .unwrap_or(false)
            || crate::providers::configured_cloud_provider(self)
        {
            return model;
        }
        model_id("opus".into())
    }

    pub(crate) fn pinned_main_model(&self, family: &str) -> Option<String> {
        self.model_environment(family_model_environment(family)?)
            .filter(|model| {
                !model.trim().is_empty() && (family == "fable" || !requires_explicit_model(model))
            })
    }

    pub(crate) fn pinned_model_display(&self, family: &str) -> (Option<String>, Option<String>) {
        let key = family_model_environment(family).expect("pinned model family");
        let [name, description] = ["NAME", "DESCRIPTION"].map(|suffix| {
            self.model_environment(&format!("{key}_{suffix}"))
                .filter(|value| !value.trim().is_empty())
        });
        (name, description)
    }
}
