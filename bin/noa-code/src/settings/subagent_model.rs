use noa_code_anthropic::strip_extended_context_suffix;

use crate::providers::Backend;

use super::effort::effort_rank;
use super::model_catalog::{
    KNOWN_ANTHROPIC_MODELS, claude_release_id, family_alias, is_opus_plan, model_id,
};
use super::session_model::family_model_environment;
use super::{SUBAGENT_EFFORT, SUBAGENT_MODEL, SUBAGENT_MODEL_FORCE, Settings};

impl Settings {
    pub fn subagent_model(
        &self,
        requested: Option<&str>,
        parent: &str,
        main: &str,
        builtin_explore: bool,
    ) -> (String, Option<String>) {
        let configured = self.model_environment(SUBAGENT_MODEL);
        let configured = configured
            .as_deref()
            .map(str::trim)
            .filter(|model| !matches!(*model, "" | "inherit"));
        let forced = self.forces_subagent_model();
        let inherited = if forced && !builtin_explore {
            main
        } else {
            parent
        };
        let explore_default = builtin_explore
            .then_some(inherited)
            .filter(|model| self.model_family(model) == Some("fable"))
            .map(|_| "opus");
        let (requested, same_family_parent) = if forced {
            (configured.or(explore_default), None)
        } else if requested.is_some() {
            (requested, Some(parent))
        } else {
            (
                explore_default.or(configured.filter(|_| !builtin_explore)),
                None,
            )
        };
        let Some(requested) = requested.filter(|model| *model != "inherit") else {
            return (inherited.into(), None);
        };
        let model = self.subagent_model_id(requested, same_family_parent);
        if self.denies_model(&model) {
            return (inherited.into(), Some(model));
        }
        if self.allows_model(&model) {
            return (model, None);
        }
        let fallback = self
            .allowed_family_model(requested)
            .or_else(|| {
                let default = configured?;
                let configured = self.subagent_model_id(default, None);
                if self.allows_model(&configured) {
                    Some(configured)
                } else {
                    self.allowed_family_model(default)
                }
            })
            .unwrap_or_else(|| inherited.into());
        (fallback, Some(model))
    }

    pub fn forces_subagent_model(&self) -> bool {
        self.model_environment(SUBAGENT_MODEL_FORCE).as_deref() == Some("1")
    }

    pub(crate) fn subagent_model_id(&self, name: &str, parent: Option<&str>) -> String {
        if is_opus_plan(name) {
            return self
                .request_model(Backend::Anthropic, name, self.permissions.planning())
                .into_owned();
        }
        let base = strip_extended_context_suffix(name).unwrap_or(name);
        if let Some(env) = family_model_environment(base) {
            if let Some(parent) = parent.filter(|model| self.model_family(model) == Some(base)) {
                return self.with_context_suffix(parent.into(), base != name);
            }
            if let Some(pinned) = self
                .model_environment(env)
                .filter(|value| !value.trim().is_empty())
            {
                return self.with_context_suffix(pinned, base != name);
            }
        }
        self.with_context_suffix(model_id(name.into()), false)
    }

    pub(super) fn allowed_family_model(&self, alias: &str) -> Option<String> {
        let family = family_alias(alias)?;
        let extended =
            strip_extended_context_suffix(alias).is_some() && !self.extended_context_disabled();
        self.newest_family_model(family, |model| {
            self.allows_model(model) && (!extended || self.supports_extended_context(model))
        })
        .map(|model| self.with_context_suffix(model, extended))
    }

    pub(super) fn newest_family_model(
        &self,
        alias: &str,
        permitted: impl Fn(&str) -> bool,
    ) -> Option<String> {
        family_model_environment(alias)?;
        let prefix = format!("claude-{alias}-");
        self.configured_models()
            .chain(KNOWN_ANTHROPIC_MODELS.iter().copied())
            .filter(|model| permitted(model))
            .filter_map(|model| {
                let source = self.model_override_source(model).unwrap_or(model);
                let version = claude_release_id(source)?.strip_prefix(&prefix)?;
                let version = version
                    .split('-')
                    .map(str::parse::<u32>)
                    .collect::<Result<Vec<_>, _>>()
                    .ok()?;
                Some((version, model))
            })
            .max()
            .map(|(_, model)| model.into())
    }

    pub fn subagent_effort(
        &self,
        model: &str,
        explicit: Option<&str>,
        main: (&str, &str),
    ) -> String {
        let configured = self.model_environment(SUBAGENT_EFFORT);
        let requested = explicit.or(configured
            .as_deref()
            .filter(|value| effort_rank(value).is_some()));
        if model == main.0 && requested.is_none() {
            return main.1.into();
        }
        let default = self.default_model_effort(model, "high");
        self.effort(model, requested, &default)
    }
}
