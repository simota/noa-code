use serde_json::Value;

use super::model_catalog::canonical_id;
use super::model_policy::rank;
use super::{
    DISABLE_ULTRATHINK, DISABLE_WORKFLOWS, DISABLE_WORKFLOWS_ENV, EFFORT_LEVEL, EFFORTS,
    ENABLE_WORKFLOWS, Settings,
};

pub(super) fn effort_rank(effort: &str) -> Option<usize> {
    EFFORTS.iter().position(|&candidate| candidate == effort)
}

impl Settings {
    pub fn effort(&self, model: &str, requested: Option<&str>, default: &str) -> String {
        let environment = self.model_environment(EFFORT_LEVEL);
        self.resolve_effort(model, requested, default, environment.as_deref())
    }

    pub(crate) fn ultrathink_enabled(&self) -> bool {
        self.model_environment(DISABLE_ULTRATHINK).as_deref() != Some("1")
    }

    pub(crate) fn ultracode_preference(&self) -> Option<bool> {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("ultracode").and_then(Value::as_bool))
    }

    pub(crate) fn workflows_disabled(&self) -> bool {
        self.model_environment(DISABLE_WORKFLOWS_ENV).as_deref() == Some("1")
            || self
                .layers
                .iter()
                .rev()
                .find_map(|layer| layer.get(DISABLE_WORKFLOWS).and_then(Value::as_bool))
                .unwrap_or(false)
            || self
                .layers
                .iter()
                .rev()
                .find_map(|layer| layer.get(ENABLE_WORKFLOWS).and_then(Value::as_bool))
                == Some(false)
    }

    pub(crate) fn sdk_effort(&self, model: &str, requested: &str, default: &str) -> String {
        let environment = self.model_environment(EFFORT_LEVEL);
        let level = environment
            .as_deref()
            .filter(|level| effort_rank(level).is_some())
            .unwrap_or(requested);
        self.resolve_effort(model, Some(level), default, environment.as_deref())
    }

    pub(super) fn resolve_effort(
        &self,
        model: &str,
        requested: Option<&str>,
        default: &str,
        environment: Option<&str>,
    ) -> String {
        let behavior = self.model_behavior(model);
        if behavior.supports_effort() == Some(false) {
            return "auto".into();
        }
        let reference = canonical_id(behavior.reference_model(model));
        let canonical = canonical_id(model);
        let mut levels = self.layers.iter().rev().map(|layer| {
            let per_model = layer
                .get("modelSettings")
                .and_then(|models| models.get(model).or_else(|| models.get(canonical)));
            let rank_in_scope = |key, permitted| {
                per_model
                    .and_then(|settings| rank(settings.get(key), permitted))
                    .or_else(|| rank(layer.get(key), permitted))
            };
            (
                rank_in_scope("effortLevel", &EFFORTS[..4]),
                rank_in_scope("maxEffortLevel", &EFFORTS),
            )
        });
        let cap = levels.clone().filter_map(|(_, cap)| cap).min().unwrap_or(4);
        let default = effort_rank(default).unwrap_or(2);
        let chosen = if matches!(environment, Some("auto" | "unset")) {
            if cap == 4 {
                return "auto".into();
            }
            default
        } else if requested == Some("auto") {
            default
        } else {
            environment
                .and_then(effort_rank)
                .or_else(|| requested.and_then(effort_rank))
                .or_else(|| levels.find_map(|(effort, _)| effort))
                .unwrap_or(default)
        };
        let effective = chosen.min(cap);
        let effective = if effective == 3
            && behavior.supports("xhigh_effort").is_none()
            && matches!(reference, "claude-opus-4-6" | "claude-sonnet-4-6")
        {
            2
        } else {
            effective
        };
        behavior.clamp_effort(EFFORTS[effective]).into()
    }
}
