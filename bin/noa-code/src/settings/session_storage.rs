use std::io;
use std::path::Path;

use serde_json::Value;

use super::environment::enabled_switch;
use super::local::update_settings_file;
use super::{DISABLE_FILE_CHECKPOINTS, ENABLE_SDK_CHECKPOINTS, FILE_CHECKPOINTING, Settings};

impl Settings {
    pub fn cleanup_period(&self) -> Option<std::time::Duration> {
        if self.invalid_settings {
            return None;
        }
        let mut days = self
            .layers
            .iter()
            .rev()
            .filter_map(|layer| layer.get("cleanupPeriodDays"))
            .map(|value| value.as_u64().filter(|&days| days > 0)?.checked_mul(86_400));
        let seconds = days.next().unwrap_or(Some(30 * 86_400))?;
        days.all(|value| value.is_some())
            .then(|| std::time::Duration::from_secs(seconds))
    }

    pub fn file_checkpointing(&self) -> (bool, bool) {
        self.boolean_preference(FILE_CHECKPOINTING)
    }

    pub fn file_checkpointing_disabled(&self) -> bool {
        self.model_environment(DISABLE_FILE_CHECKPOINTS)
            .as_deref()
            .is_some_and(enabled_switch)
    }

    pub fn sdk_checkpointing_requested(&self) -> bool {
        self.model_environment(ENABLE_SDK_CHECKPOINTS)
            .as_deref()
            .is_some_and(enabled_switch)
    }

    pub fn save_file_checkpointing(user: &Path, enabled: bool) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(FILE_CHECKPOINTING.into(), Value::Bool(enabled));
            Ok(())
        })
    }
}
