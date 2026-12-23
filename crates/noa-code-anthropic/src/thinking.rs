use serde_json::{Value, json};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelBehavior {
    pub reference: Option<String>,
    pub supported_capabilities: Option<String>,
}

impl ModelBehavior {
    pub fn reference_model<'a>(&'a self, model: &'a str) -> &'a str {
        self.reference.as_deref().unwrap_or(model)
    }

    pub fn supports(&self, capability: &str) -> Option<bool> {
        self.supported_capabilities.as_ref().map(|capabilities| {
            capabilities
                .split(',')
                .any(|value| value.trim() == capability)
        })
    }

    pub fn supports_effort(&self) -> Option<bool> {
        self.supports("effort")
            .or_else(|| self.reference.as_deref().map(effort_supported))
    }

    pub fn clamp_effort<'a>(&self, effort: &'a str) -> &'a str {
        match effort {
            "max" if self.supports("max_effort") == Some(false) => {
                if self.supports("xhigh_effort") == Some(true) {
                    "xhigh"
                } else {
                    "high"
                }
            }
            "xhigh" if self.supports("xhigh_effort") == Some(false) => "high",
            _ => effort,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThinkingMode {
    #[default]
    Auto,
    Adaptive,
    Enabled,
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThinkingDisplay {
    Summarized,
    Omitted,
    Highlights,
}

impl ThinkingDisplay {
    fn for_api(self) -> &'static str {
        match self {
            Self::Summarized => "summarized",
            Self::Omitted | Self::Highlights => "omitted",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThinkingConfig {
    pub mode: ThinkingMode,
    pub budget: Option<u32>,
    pub display: Option<ThinkingDisplay>,
    pub omit: bool,
    pub fixed_legacy: bool,
}

impl ThinkingConfig {
    pub fn enabled(self) -> bool {
        self.mode != ThinkingMode::Disabled
            && (self.mode != ThinkingMode::Auto || self.budget != Some(0))
    }

    pub(crate) fn api_value(
        self,
        model: &str,
        max_tokens: u32,
        behavior: &ModelBehavior,
    ) -> Option<Value> {
        if self.omit || behavior.supports("thinking") == Some(false) {
            return None;
        }
        if !self.enabled() && !thinking_required(model) {
            return Some(json!({"type":"disabled"}));
        }
        let manual = behavior.supports("adaptive_thinking").map_or_else(
            || {
                manual_only(model)
                    || (is_model(model, "claude-opus-4-6") || is_model(model, "claude-sonnet-4-6"))
                        && (self.mode == ThinkingMode::Enabled
                            || self.mode == ThinkingMode::Auto && self.fixed_legacy)
            },
            |adaptive| !adaptive,
        );
        let mut thinking = if manual {
            let cap = max_tokens.saturating_sub(1);
            if cap < 1024 {
                return Some(json!({"type":"disabled"}));
            }
            let budget = self.budget.unwrap_or(cap).clamp(1024, cap);
            json!({"type":"enabled","budget_tokens":budget})
        } else {
            json!({"type":"adaptive"})
        };
        if let Some(display) = self.display {
            thinking["display"] = json!(display.for_api());
        }
        Some(thinking)
    }
}

pub fn thinking_required(model: &str) -> bool {
    is_model(model, "claude-opus-5-5")
        || is_model(model, "claude-sonnet-5-5")
        || is_model(model, "claude-haiku-5-5")
        || model.starts_with("claude-fable-")
        || model.starts_with("claude-mythos-")
}

pub(crate) fn output_effort<'a>(
    model: &str,
    effort: &'a str,
    thinking: &Value,
    behavior: &ModelBehavior,
    always: bool,
) -> Option<&'a str> {
    let effort = behavior.clamp_effort(effort);
    let recognized = behavior
        .supports("effort")
        .unwrap_or_else(|| effort_supported(model));
    if effort == "auto" || !recognized && !(always && effort_supported(model)) {
        return None;
    }
    if thinking["type"] == "disabled"
        && is_model(model, "claude-opus-5")
        && matches!(effort, "xhigh" | "max")
    {
        Some("high")
    } else {
        Some(effort)
    }
}

fn effort_supported(model: &str) -> bool {
    !manual_only(model) || is_model(model, "claude-opus-4-5")
}

pub(crate) fn manual_interleaving(model: &str) -> bool {
    manual_only(model) || is_model(model, "claude-sonnet-4-6")
}

fn manual_only(model: &str) -> bool {
    [
        "claude-opus-4-5",
        "claude-sonnet-4-5",
        "claude-haiku-4-5",
        "claude-opus-4-1",
        "claude-opus-4-20250514",
        "claude-sonnet-4-20250514",
        "claude-opus-4-0",
        "claude-sonnet-4-0",
    ]
    .iter()
    .any(|name| is_model(model, name))
}

fn is_model(model: &str, name: &str) -> bool {
    crate::strip_extended_context_suffix(model)
        .unwrap_or(model)
        .strip_prefix(name)
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('-'))
}
