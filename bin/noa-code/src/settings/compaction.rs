use std::io;
use std::path::Path;

use serde_json::Value;

use super::context_window::{ContextCapability, model_output_cap};
use super::environment::process_environment;
use super::local::update_settings_file;
use super::model_catalog::canonical_id;
use super::model_policy::model_preferences;
use super::{
    AUTO_COMPACT_ENABLED, AUTO_COMPACT_PERCENT, AUTO_COMPACT_WINDOW, DISABLE_AUTO_COMPACT,
    DISABLE_COMPACT, IDLE_COMPACT_MIN_TOKENS, IDLE_COMPACTION, Settings,
};

const COMPACTION_BUFFER: i64 = 13_000;

const COMPACTION_OUTPUT_RESERVE: u32 = 20_000;

const MAX_AUTO_COMPACT_ENV: u32 = 1_000_000;

const MIN_AUTO_COMPACT_WINDOW: u32 = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionWindow {
    Auto,
    Tokens(u32),
}

impl std::str::FromStr for CompactionWindow {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        if value.eq_ignore_ascii_case("auto") {
            return Ok(Self::Auto);
        }
        token_count(value, true)
            .filter(|&tokens| tokens >= MIN_AUTO_COMPACT_WINDOW)
            .map(Self::Tokens)
            .ok_or("expected auto or at least 100k tokens (for example, 500k, 200000, or 200)")
    }
}

impl std::fmt::Display for CompactionWindow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auto => formatter.write_str("auto"),
            Self::Tokens(tokens) => write!(formatter, "{tokens} tokens"),
        }
    }
}

pub(super) fn token_count(text: &str, shorthand: bool) -> Option<u32> {
    let (number, scale) = match text.as_bytes().last()? {
        b'k' | b'K' => (&text[..text.len() - 1], 1_000.0),
        b'm' | b'M' => (&text[..text.len() - 1], 1_000_000.0),
        _ => {
            let value: u32 = text.parse().ok()?;
            return Some(if shorthand && (100..=1_000).contains(&value) {
                value * 1_000
            } else {
                value
            });
        }
    };
    if !number
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return None;
    }
    let tokens = (number.parse::<f64>().ok()? * scale).round();
    (tokens <= f64::from(u32::MAX)).then_some(tokens as u32)
}

pub struct AutoCompaction {
    pub window: u32,
    pub trigger: i64,
    pub(crate) sdk_trigger: i64,
    pub(crate) explicit_window: bool,
}

impl AutoCompaction {
    pub(crate) fn input_threshold(&self) -> u32 {
        u32::try_from(self.trigger).unwrap_or_default()
    }
}

fn parse_compaction_percent(value: &str) -> Option<f64> {
    let value = value.trim_start();
    let bytes = value.as_bytes();
    let digits = |suffix: &[u8]| {
        suffix
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };
    let mut end = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    end += digits(&bytes[end..]);
    if bytes.get(end) == Some(&b'.') {
        end += 1;
        end += digits(&bytes[end..]);
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let start = end + 1;
        let start = start + usize::from(matches!(bytes.get(start), Some(b'+' | b'-')));
        let count = digits(&bytes[start..]);
        if count > 0 {
            end = start + count;
        }
    }
    let percent = value[..end].parse::<f64>().ok()?;
    (percent > 0.0 && percent <= 100.0).then_some(percent)
}

impl Settings {
    pub(super) fn compaction_environment(&self, key: &str) -> Option<String> {
        process_environment(key).or_else(|| self.model_environment(key))
    }

    pub fn auto_compaction_enabled(&self) -> bool {
        !self.auto_compaction_disabled() && self.auto_compaction_preference().0
    }

    pub fn idle_compaction_preference(&self) -> (bool, bool) {
        let (enabled, overridden) = self.boolean_preference(IDLE_COMPACTION);
        if overridden {
            return (enabled, true);
        }
        let personal = self
            .personal_idle_compaction
            .read()
            .expect("idle compaction preference");
        (personal.unwrap_or(enabled), false)
    }

    pub fn idle_compaction_min_tokens(&self) -> u64 {
        self.compaction_environment(IDLE_COMPACT_MIN_TOKENS)
            .and_then(|text| text.parse::<u64>().ok())
            .filter(|tokens| *tokens > 0)
            .map_or(200_000, |tokens| tokens.max(100_000))
    }

    pub fn save_idle_compaction(
        &self,
        user: &Path,
        enabled: bool,
        use_personal: bool,
    ) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(IDLE_COMPACTION.into(), Value::Bool(enabled));
            Ok(())
        })?;
        if use_personal {
            *self
                .personal_idle_compaction
                .write()
                .expect("idle compaction preference") = Some(enabled);
        }
        Ok(())
    }

    pub fn auto_compaction_disabled(&self) -> bool {
        self.compaction_disabled()
            || self.compaction_environment(DISABLE_AUTO_COMPACT).as_deref() == Some("1")
    }

    pub(crate) fn compaction_disabled(&self) -> bool {
        self.compaction_environment(DISABLE_COMPACT)
            .is_some_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
    }

    pub fn auto_compaction_preference(&self) -> (bool, bool) {
        let (enabled, overridden) = self.boolean_preference(AUTO_COMPACT_ENABLED);
        if overridden {
            return (enabled, true);
        }
        let personal = self
            .personal_auto_compact
            .read()
            .expect("auto-compact preference");
        (personal.unwrap_or(enabled), false)
    }

    pub fn save_auto_compaction(
        &self,
        user: &Path,
        enabled: bool,
        use_personal: bool,
    ) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(AUTO_COMPACT_ENABLED.into(), Value::Bool(enabled));
            Ok(())
        })?;
        if use_personal {
            *self
                .personal_auto_compact
                .write()
                .expect("auto-compact preference") = Some(enabled);
        }
        Ok(())
    }

    pub fn environment_compaction_window(&self) -> Option<CompactionWindow> {
        let value = self.compaction_environment(AUTO_COMPACT_WINDOW)?;
        token_count(value.trim(), false)
            .filter(|&tokens| tokens != 0)
            .map(|tokens| {
                CompactionWindow::Tokens(
                    tokens.clamp(MIN_AUTO_COMPACT_WINDOW, MAX_AUTO_COMPACT_ENV),
                )
            })
    }

    pub fn auto_compaction(
        &self,
        model: &str,
        launch: Option<CompactionWindow>,
        personal: Option<CompactionWindow>,
        upper_bound: Option<u32>,
    ) -> AutoCompaction {
        let window = self
            .environment_compaction_window()
            .or(launch)
            .or_else(|| {
                let canonical = canonical_id(model);
                let read = |value: &Value| {
                    if let Some(tokens) = value.as_u64() {
                        u32::try_from(tokens)
                            .ok()
                            .filter(|&tokens| tokens >= MIN_AUTO_COMPACT_WINDOW)
                            .map(CompactionWindow::Tokens)
                    } else {
                        value.as_str()?.parse().ok()
                    }
                };
                self.layers
                    .iter()
                    .enumerate()
                    .rev()
                    .find_map(|(index, layer)| {
                        let configured = || {
                            layer
                                .get("modelSettings")
                                .and_then(|models| {
                                    models.get(model).or_else(|| models.get(canonical))
                                })
                                .and_then(|model| model.get("autoCompactWindow"))
                                .and_then(read)
                                .or_else(|| layer.get("autoCompactWindow").and_then(read))
                        };
                        if self.personal_layer == Some(index) {
                            personal.or_else(configured)
                        } else {
                            configured()
                        }
                    })
                    .or(personal)
            })
            .unwrap_or(CompactionWindow::Auto);
        let explicit_window =
            matches!(window, CompactionWindow::Tokens(_)) || upper_bound.is_some();
        let (context_limit, declared, capability) = self.context_limit(model);
        let percent = self
            .compaction_environment(AUTO_COMPACT_PERCENT)
            .and_then(|value| parse_compaction_percent(&value));
        let window = match window {
            CompactionWindow::Auto
                if percent.is_none() && !declared && capability == ContextCapability::Native =>
            {
                context_limit.min(400_000)
            }
            CompactionWindow::Auto => context_limit,
            CompactionWindow::Tokens(tokens) => tokens.min(context_limit),
        };
        let window = upper_bound.map_or(window, |bound| window.min(bound));
        let output_reserve = self
            .configured_max_output_tokens()
            .unwrap_or(COMPACTION_OUTPUT_RESERVE)
            .min(model_output_cap(self.model_behavior_reference(model)))
            .min(COMPACTION_OUTPUT_RESERVE);
        let effective_window = i64::from(window) - i64::from(output_reserve);
        let sdk_trigger = effective_window - COMPACTION_BUFFER;
        let trigger = percent.map_or(sdk_trigger, |percent| {
            sdk_trigger.min((effective_window as f64 * (percent / 100.0)).floor() as i64)
        });
        AutoCompaction {
            window,
            trigger,
            sdk_trigger,
            explicit_window,
        }
    }

    pub fn save_auto_compact_window(
        &self,
        user: &Path,
        model: &str,
        window: CompactionWindow,
    ) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            model_preferences(object, model)?.insert(
                "autoCompactWindow".into(),
                match window {
                    CompactionWindow::Auto => Value::String("auto".into()),
                    CompactionWindow::Tokens(tokens) => Value::from(tokens),
                },
            );
            Ok(())
        })
    }
}
