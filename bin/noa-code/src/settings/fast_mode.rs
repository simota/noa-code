use std::io;
use std::path::Path;

use serde_json::Value;

use super::Settings;
use super::environment::enabled_switch;
use super::local::update_settings_file;

impl Settings {
    pub(crate) fn fast_mode_disabled(&self) -> bool {
        self.managed_fast_setting("fastMode") == Some(false)
            || self.fast_mode_disabled_by_env()
            || self.cloud_fast_mode_unavailable()
    }

    pub(crate) fn cloud_fast_mode_unavailable(&self) -> bool {
        crate::providers::cloud_fast_mode_unavailable(&self.gateway_settings())
    }

    pub(crate) fn fast_mode_disabled_by_env(&self) -> bool {
        self.model_environment("CLAUDE_CODE_DISABLE_FAST_MODE")
            .as_deref()
            .is_some_and(enabled_switch)
    }

    pub(crate) fn managed_fast_setting(&self, key: &str) -> Option<bool> {
        let (_, layers) = self.managed_plugins.configuration();
        layers
            .iter()
            .rev()
            .find_map(|layer| layer.get(key)?.as_bool())
    }

    pub(crate) fn fast_mode_per_session(&self) -> bool {
        self.layers.iter().any(|layer| {
            layer
                .get("fastModePerSessionOptIn")
                .and_then(Value::as_bool)
                == Some(true)
        })
    }

    pub(crate) fn personal_fast_mode(&self) -> Option<&str> {
        let layer = self.layers.get(self.personal_layer?)?;
        (layer.get("fastMode")?.as_bool() == Some(true)).then(|| {
            layer
                .get("fastModeModel")
                .and_then(Value::as_str)
                .unwrap_or("opus")
        })
    }

    pub(crate) fn save_fast_mode(user: &Path, enabled: bool, fable: bool) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert("fastMode".into(), Value::from(enabled));
            if enabled && fable {
                object.insert("fastModeModel".into(), Value::from("fable"));
            } else {
                object.remove("fastModeModel");
            }
            Ok(())
        })
    }
}
