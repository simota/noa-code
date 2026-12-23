use noa_code_anthropic::strip_extended_context_suffix;

use super::compaction::AutoCompaction;
use super::model_catalog::{
    BEDROCK_APPLICATION_PROFILE, KNOWN_ANTHROPIC_MODELS, canonical_id, suggest_model_name,
};
use super::{
    DISABLE_EXTENDED_CONTEXT, DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT, MAX_CONTEXT_TOKENS,
    MAX_OUTPUT_TOKENS, MODEL_CAPABILITY_ENV, Settings,
};

fn parse_context_limit(value: &str) -> Option<u32> {
    let tokens = positive_integer_prefix(value).parse::<u32>().ok()?;
    (tokens != 0).then_some(tokens)
}

fn positive_integer_prefix(value: &str) -> &str {
    let value = value.trim_start();
    let digits = value.strip_prefix('+').unwrap_or(value);
    let end = digits.bytes().take_while(u8::is_ascii_digit).count();
    &digits[..end]
}

pub(crate) fn context_model_release(model: &str) -> Option<&'static str> {
    let model = model.to_ascii_lowercase();
    KNOWN_ANTHROPIC_MODELS
        .iter()
        .copied()
        .chain(["claude-3-5-sonnet", "claude-3-opus"])
        .map(canonical_id)
        .filter(|&known| {
            model.match_indices(known).any(|(start, _)| {
                let suffix = &model[start + known.len()..];
                let tail = suffix.strip_prefix('-').unwrap_or(suffix);
                let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
                digits == 0 || suffix.starts_with('-') && digits == 8
            })
        })
        .max_by_key(|known| known.len())
}

pub(crate) fn model_output_cap(model: &str) -> u32 {
    match context_model_release(model) {
        Some("claude-3-haiku" | "claude-3-opus") => 4_096,
        Some("claude-3-5-haiku" | "claude-3-5-sonnet") => 8_192,
        Some(
            "claude-3-7-sonnet" | "claude-sonnet-4" | "claude-sonnet-4-5" | "claude-haiku-4-5"
            | "claude-opus-4-5",
        ) => 64_000,
        _ => 128_000,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ContextCapability {
    Standard,
    Variant,
    Native,
    Unknown,
}

impl ContextCapability {
    fn for_model(id: &str) -> Self {
        match id {
            "claude-opus-4-6" | "claude-sonnet-4-6" => Self::Variant,
            "claude-opus-4-7"
            | "claude-opus-4-8"
            | "claude-opus-5"
            | "claude-opus-5-5"
            | "claude-sonnet-5"
            | "claude-sonnet-5-5"
            | "claude-haiku-5-5"
            | "claude-fable-5"
            | "claude-fable-5-1"
            | "claude-fable-5-2"
            | "claude-mythos-preview"
            | "claude-mythos-5"
            | "claude-mythos-5-1"
            | "claude-mythos-5-2" => Self::Native,
            _ => Self::Standard,
        }
    }
}

pub(crate) fn has_extended_context_variant(model: &str) -> bool {
    context_model_release(model).is_some_and(|release| {
        matches!(
            ContextCapability::for_model(release),
            ContextCapability::Variant
        ) || matches!(release, "claude-sonnet-4" | "claude-sonnet-4-5")
    })
}

impl Settings {
    pub fn model_context_window(&self, model: &str) -> u32 {
        self.context_limit(model).0
    }

    pub(crate) fn configured_max_output_tokens(&self) -> Option<u32> {
        let value = self.model_environment(MAX_OUTPUT_TOKENS)?;
        let digits = positive_integer_prefix(&value);
        if digits.is_empty() {
            return None;
        }
        let tokens = digits.parse::<u32>().unwrap_or(u32::MAX);
        (tokens > 0).then_some(tokens)
    }

    pub(super) fn context_limit(&self, model: &str) -> (u32, bool, ContextCapability) {
        let disabled = self.extended_context_disabled();
        let capability = self.context_capability(model);
        let known = capability != ContextCapability::Unknown;
        let extended = strip_extended_context_suffix(model).is_some()
            || strip_extended_context_suffix(self.model_behavior_reference(model)).is_some();
        if let Some(tokens) = self
            .compaction_environment(MAX_CONTEXT_TOKENS)
            .and_then(|value| parse_context_limit(&value))
            && (self.compaction_disabled()
                || !known && (!extended || disabled || tokens >= 1_000_000))
        {
            let limit = if disabled && known {
                tokens.min(200_000)
            } else {
                tokens
            };
            return (limit, true, capability);
        }
        if !disabled
            && (extended
                || matches!(
                    capability,
                    ContextCapability::Native | ContextCapability::Unknown
                ))
        {
            (1_000_000, false, capability)
        } else {
            (200_000, false, capability)
        }
    }

    pub(crate) fn extended_context_disabled(&self) -> bool {
        self.compaction_environment(DISABLE_EXTENDED_CONTEXT)
            .as_deref()
            == Some("1")
    }

    pub(super) fn supports_extended_context(&self, model: &str) -> bool {
        self.context_capability(model) != ContextCapability::Standard
    }

    pub(crate) fn has_extended_context_variant(&self, model: &str) -> bool {
        self.context_capability(model) == ContextCapability::Variant
    }

    pub(crate) fn has_native_extended_context(&self, model: &str) -> bool {
        self.context_capability(model) == ContextCapability::Native
    }

    pub(crate) fn compact_only_on_overflow(&self, model: &str) -> bool {
        self.context_capability(model) == ContextCapability::Unknown
            && self
                .compaction_environment(DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT)
                .is_some_and(|value| {
                    matches!(
                        value.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    )
                })
    }

    pub(crate) fn assumed_context_window(
        &self,
        model: &str,
        window: &AutoCompaction,
    ) -> Option<u32> {
        if window.explicit_window
            || model.contains(BEDROCK_APPLICATION_PROFILE)
            || !self.extended_context_disabled()
                && (strip_extended_context_suffix(model).is_some()
                    || strip_extended_context_suffix(self.model_behavior_reference(model))
                        .is_some())
        {
            return None;
        }
        let (assumed, declared, capability) = self.context_limit(model);
        (!declared
            && capability == ContextCapability::Unknown
            && !self.compact_only_on_overflow(model))
        .then_some(assumed)
    }

    pub(crate) fn direct_anthropic_endpoint(&self) -> bool {
        let base = self.model_environment(crate::providers::ANTHROPIC_BASE_URL);
        let direct = match base.as_deref() {
            None | Some("") => true,
            Some(base) => reqwest::Url::parse(base).is_ok_and(|url| {
                url.host_str() == Some("api.anthropic.com") && url.port().is_none()
            }),
        };
        direct
            && !crate::providers::uses_cloud_provider()
            && !crate::providers::has_configured_cloud_provider(|key| self.model_environment(key))
    }

    pub(crate) fn model_typo_suggestion(&self, model: &str) -> Option<&'static str> {
        if !self.direct_anthropic_endpoint() {
            return None;
        }
        let matches_model = |name: &str| {
            let base = strip_extended_context_suffix(name).unwrap_or(name);
            model.eq_ignore_ascii_case(base)
        };
        if MODEL_CAPABILITY_ENV.iter().any(|key| {
            self.model_environment(key)
                .as_deref()
                .is_some_and(matches_model)
        }) || self
            .configured_model_picker_rows()
            .filter_map(|row| row["model"].as_str())
            .any(matches_model)
        {
            return None;
        }
        suggest_model_name(model)
    }

    pub(crate) fn unenforced_200k_limit(
        &self,
        model: &str,
        window: &AutoCompaction,
    ) -> Option<bool> {
        if !self.extended_context_disabled() {
            return None;
        }
        let unknown = self.context_capability(model) == ContextCapability::Unknown;
        if unknown && model.contains(BEDROCK_APPLICATION_PROFILE) {
            return None;
        }
        let needs_explicit_window =
            self.compact_only_on_overflow(model) || self.uses_extended_context_beta(model);
        (window.window > 200_000 || !window.explicit_window && needs_explicit_window)
            .then_some(unknown)
    }

    fn uses_extended_context_beta(&self, model: &str) -> bool {
        use crate::providers::{ANTHROPIC_BETAS, CONTEXT_BETA};

        matches!(
            context_model_release(self.model_behavior_reference(model)),
            Some("claude-sonnet-4" | "claude-sonnet-4-5")
        ) && (self.flag_betas.iter().any(|name| name == CONTEXT_BETA)
            || self
                .model_environment(ANTHROPIC_BETAS)
                .is_some_and(|betas| betas.split(',').any(|beta| beta.trim() == CONTEXT_BETA)))
    }

    pub(super) fn context_capability(&self, model: &str) -> ContextCapability {
        let reference = self.model_behavior_reference(model);
        context_model_release(reference)
            .map_or(ContextCapability::Unknown, ContextCapability::for_model)
    }

    pub(super) fn with_context_suffix(&self, mut model: String, extended: bool) -> String {
        if (extended || strip_extended_context_suffix(&model).is_some())
            && !self.extended_context_disabled()
        {
            if self.context_capability(&model) == ContextCapability::Native {
                if let Some(base) = strip_extended_context_suffix(&model) {
                    model.truncate(base.len());
                }
            } else if let Some(base) = model.strip_suffix("[1M]") {
                model.truncate(base.len());
                model.push_str("[1m]");
            } else if extended && strip_extended_context_suffix(&model).is_none() {
                model.push_str("[1m]");
            }
        }
        model
    }
}
