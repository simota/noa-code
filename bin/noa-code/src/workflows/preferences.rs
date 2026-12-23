use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::{DEFAULT_PREFIX_STAGGER_MS, KEYWORD_TRIGGER_ENABLED, SIZE_GUIDELINE};
use crate::settings;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SizeGuideline {
    Unrestricted,
    Small,
    #[default]
    Medium,
    Large,
}

impl SizeGuideline {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "unrestricted" => Some(Self::Unrestricted),
            "small" => Some(Self::Small),
            "medium" => Some(Self::Medium),
            "large" => Some(Self::Large),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Unrestricted => "unrestricted",
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
        }
    }

    pub(crate) fn prompt_advice(self) -> Option<&'static str> {
        match self {
            Self::Unrestricted => None,
            Self::Small => Some(
                "Dynamic workflow size guideline (small): aim for fewer than 5 agents unless the task calls for more.",
            ),
            Self::Medium => Some(
                "Dynamic workflow size guideline (medium): aim for fewer than 10 agents unless the task calls for more.",
            ),
            Self::Large => Some(
                "Dynamic workflow size guideline (large): aim for fewer than 50 agents unless the task calls for more.",
            ),
        }
    }
}

fn default_max_concurrent_agents(available_cpus: usize) -> usize {
    available_cpus.clamp(1, 16)
}

pub(crate) fn parse_max_concurrent_agents(raw: Option<&str>, available_cpus: usize) -> usize {
    let default = default_max_concurrent_agents(available_cpus);
    let Some(raw) = raw else {
        return default;
    };
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return default;
    }
    match raw.parse::<usize>().ok() {
        Some(value) if (1..=256).contains(&value) => value,
        _ => default,
    }
}

pub(crate) fn parse_prefix_stagger_ms(
    raw: Option<&str>,
    prompt_caching_disabled: bool,
) -> Duration {
    if prompt_caching_disabled {
        return Duration::ZERO;
    }
    let millis = raw
        .and_then(noa_code_core::env::plain_number)
        .unwrap_or(DEFAULT_PREFIX_STAGGER_MS);
    Duration::from_millis(millis)
}

pub(crate) fn save_size_guideline(
    user_config: Option<&Path>,
    guideline: SizeGuideline,
) -> Result<(), String> {
    let Some(path) = crate::mcp::global_config(user_config) else {
        return Err("Global config path is unavailable.".into());
    };
    let (Some(dir), Some(file)) = (
        path.parent(),
        path.file_name().and_then(std::ffi::OsStr::to_str),
    ) else {
        return Err("Global config path is unavailable.".into());
    };
    settings::update_settings_file(dir, file, |object| {
        object.insert(SIZE_GUIDELINE.into(), json!(guideline.as_str()));
        Ok(())
    })
    .map_err(|error| format!("Cannot update {}: {error}", path.display()))
}

pub(crate) fn save_keyword_trigger(user_config: &Path, enabled: bool) -> Result<(), String> {
    settings::update_settings_file(user_config, "settings.json", |object| {
        object.insert(KEYWORD_TRIGGER_ENABLED.into(), Value::Bool(enabled));
        Ok(())
    })
    .map_err(|error| format!("Cannot update {}: {error}", user_config.display()))
}
