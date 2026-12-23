use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;

use noa_code_tools::ClaudePermissionMode;
use serde_json::{Map, Value};

use super::local::update_settings_file;
use super::{AUTO_MODE_SETUP_OFFER_DISMISSED, Settings, USE_AUTO_MODE_DURING_PLAN, local};

pub(crate) fn read_personal_auto_mode(user: &Path) -> io::Result<Option<Value>> {
    let root = match user.canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(local::read_object(&root.join("settings.json"), &root)?.remove("autoMode"))
}

pub(crate) fn reset_personal_auto_mode(user: &Path, reviewed: &Value) -> io::Result<()> {
    update_settings_file(user, "settings.json", |settings| {
        if settings.get("autoMode") != Some(reviewed) {
            return Err(io::Error::other(
                "Personal auto mode settings changed during confirmation",
            ));
        }
        settings.remove("autoMode");
        Ok(())
    })
}

impl Settings {
    pub(crate) fn auto_mode_policy(
        &self,
        live_flag: Option<&Value>,
    ) -> crate::auto_permission::Policy {
        let layers = self.auto_mode_sources(live_flag);
        crate::auto_permission::Policy::from_layers(layers.iter().map(|(_, value)| value))
    }

    pub(crate) fn plan_auto_mode_preference(&self) -> (bool, bool) {
        let overridden = self.layers.iter().enumerate().any(|(index, layer)| {
            self.personal_layer != Some(index)
                && layer.get(USE_AUTO_MODE_DURING_PLAN) == Some(&Value::Bool(false))
        });
        let personal = self
            .personal_plan_auto_mode
            .read()
            .expect("plan auto mode preference");
        let enabled = personal.unwrap_or_else(|| {
            self.personal_layer.is_none_or(|index| {
                self.layers[index].get(USE_AUTO_MODE_DURING_PLAN) != Some(&Value::Bool(false))
            })
        });
        (enabled && !overridden, overridden)
    }

    pub(crate) fn save_plan_auto_mode(
        &self,
        user: &Path,
        enabled: bool,
        use_personal: bool,
    ) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(USE_AUTO_MODE_DURING_PLAN.into(), Value::Bool(enabled));
            Ok(())
        })?;
        if use_personal {
            *self
                .personal_plan_auto_mode
                .write()
                .expect("plan auto mode preference") = Some(enabled);
        }
        Ok(())
    }

    pub(crate) fn auto_mode_sources(
        &self,
        live_flag: Option<&Value>,
    ) -> Vec<(&'static str, Value)> {
        let (_, managed) = self.managed_plugins.configuration();
        let saved = self
            .personal_auto_mode
            .read()
            .expect("personal auto mode rules");
        let user = saved.as_ref().or_else(|| {
            self.personal_layer
                .and_then(|index| self.layers[index].get("autoMode"))
        });
        let flag = live_flag.or(self.flag_auto_mode.as_ref());
        user.into_iter()
            .map(|value| ("Personal", value))
            .chain(flag.into_iter().map(|value| ("Invocation", value)))
            .chain(
                managed
                    .iter()
                    .filter_map(|layer| Some(("Managed", layer.get("autoMode")?))),
            )
            .filter(|(_, value)| value.is_object())
            .map(|(source, value)| (source, value.clone()))
            .collect()
    }

    pub(crate) fn save_auto_mode_field(
        &self,
        user: &Path,
        key: &str,
        value: Value,
    ) -> io::Result<()> {
        self.update_personal_auto_mode(user, |object| {
            let entry = object
                .entry("autoMode")
                .or_insert_with(|| Value::Object(Map::new()));
            if entry.is_null() {
                *entry = Value::Object(Map::new());
            }
            let fields = entry
                .as_object_mut()
                .ok_or_else(|| io::Error::other("Personal autoMode must be a JSON object"))?;
            if value.is_null() {
                fields.remove(key);
            } else {
                fields.insert(key.to_owned(), value);
            }
            if fields.is_empty() {
                object.remove("autoMode");
            }
            Ok(())
        })
    }

    pub(crate) fn save_auto_mode_draft(
        &self,
        user: &Path,
        reviewed: Option<&Value>,
        draft: Value,
    ) -> io::Result<()> {
        self.update_personal_auto_mode(user, |settings| {
            if settings.get("autoMode") != reviewed {
                return Err(io::Error::other(
                    "Personal auto mode settings changed during review",
                ));
            }
            settings.insert("autoMode".into(), draft);
            Ok(())
        })
    }

    fn update_personal_auto_mode(
        &self,
        user: &Path,
        update: impl FnOnce(&mut Map<String, Value>) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut saved = self
            .personal_auto_mode
            .write()
            .expect("personal auto mode rules");
        let updated = update_settings_file(user, "settings.json", |object| {
            update(object)?;
            Ok(object.get("autoMode").cloned().unwrap_or(Value::Null))
        })?;
        *saved = Some(updated);
        Ok(())
    }

    pub(crate) fn has_managed_permission_default(&self) -> bool {
        self.managed_plugins.configuration().1.iter().any(|layer| {
            layer
                .get("permissions")
                .and_then(|permissions| permissions.get("defaultMode"))
                .and_then(Value::as_str)
                .is_some_and(|mode| mode.parse::<ClaudePermissionMode>().is_ok())
        })
    }

    pub(crate) fn auto_mode_setup_enabled(&self) -> bool {
        self.layers.iter().rev().find_map(|layer| {
            layer
                .get("skillOverrides")?
                .get("auto-mode-setup")?
                .as_str()
        }) != Some("off")
    }

    pub(crate) fn auto_mode_setup_offer_enabled(&self) -> bool {
        self.auto_mode_setup_enabled()
            && !self.personal_setup_offer_dismissed.load(Ordering::Relaxed)
            && !self.auto_mode_sources(None).iter().any(|(_, source)| {
                source["environment"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|rule| !rule.trim().is_empty() && rule != "$defaults")
            })
    }

    pub(crate) fn dismiss_auto_mode_setup_offer(&self, user: &Path) -> io::Result<()> {
        update_settings_file(user, "settings.json", |settings| {
            settings.insert(AUTO_MODE_SETUP_OFFER_DISMISSED.into(), Value::Bool(true));
            Ok(())
        })?;
        self.personal_setup_offer_dismissed
            .store(true, Ordering::Relaxed);
        Ok(())
    }
}
