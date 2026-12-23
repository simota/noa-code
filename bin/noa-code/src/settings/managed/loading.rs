use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Map, Value};

use super::parent::ParentSettings;
use super::plugins::collect_marketplace_declarations;
use super::{Customization, PluginPolicy, collect_plugin_options, layers};

pub(super) fn permission_lock(layers: &[Map<String, Value>]) -> bool {
    layers
        .iter()
        .rev()
        .find_map(|layer| layer.get("allowManagedPermissionRulesOnly")?.as_bool())
        .unwrap_or(false)
}

impl PluginPolicy {
    pub(crate) fn read(directory: &Path) -> io::Result<Self> {
        Self::read_with_parent(directory, None)
    }

    pub(crate) fn read_with_parent(
        directory: &Path,
        parent: Option<Arc<ParentSettings>>,
    ) -> io::Result<Self> {
        Ok(Self::with_parent(directory, layers(directory)?, parent))
    }

    pub(crate) fn reload(&self) -> io::Result<Self> {
        if self.directory.as_os_str().is_empty() {
            return Ok(self.clone());
        }
        Self::read_with_parent(&self.directory, self.parent.clone())
    }

    pub(in crate::settings) fn with_admin_layers(&self, layers: Vec<Map<String, Value>>) -> Self {
        Self::with_parent(&self.directory, layers, self.parent.clone())
    }

    pub(super) fn with_parent(
        directory: &Path,
        mut admin: Vec<Map<String, Value>>,
        parent: Option<Arc<ParentSettings>>,
    ) -> Self {
        let has_admin = admin
            .iter()
            .any(|layer| layer.values().any(|value| !value.is_null()));
        let merge_parent = admin
            .iter()
            .rev()
            .find_map(|layer| layer.get("parentSettingsBehavior"))
            .and_then(Value::as_str)
            == Some("merge");
        let mut parent_applied = false;
        if let Some(parent) = &parent
            && (!has_admin || merge_parent)
            && !parent.0.is_empty()
        {
            let mut layer = parent.0.clone();
            if permission_lock(&admin)
                && let Some(permissions) =
                    layer.get_mut("permissions").and_then(Value::as_object_mut)
            {
                permissions.remove("allow");
                permissions.remove("additionalDirectories");
            }
            let has_admin_plugins = admin
                .iter()
                .filter_map(|layer| layer.get("enabledPlugins")?.as_object())
                .flat_map(|plugins| plugins.iter())
                .filter_map(|(id, enabled)| Some((id, enabled.as_bool()?)))
                .collect::<BTreeMap<_, _>>()
                .values()
                .any(|enabled| *enabled);
            if has_admin_plugins
                || admin.iter().any(|settings| {
                    settings
                        .get("hooks")
                        .and_then(Value::as_object)
                        .is_some_and(|hooks| !hooks.is_empty())
                })
            {
                layer.remove("allowedHttpHookUrls");
                layer.remove("httpHookAllowedEnvVars");
            }
            admin.insert(0, layer);
            parent_applied = true;
        }
        let mut policy = Self::from_layers(directory, admin.into());
        policy.parent = parent;
        policy.parent_applied = parent_applied;
        policy
    }

    fn from_layers(directory: &Path, layers: Arc<[Map<String, Value>]>) -> Self {
        let mut policy = Self {
            directory: directory.to_owned(),
            layers: layers.clone(),
            ..Self::default()
        };
        for layer in layers.iter() {
            policy.marketplaces.add(layer);
            collect_plugin_options(&mut policy.plugin_configs, layer);
            collect_marketplace_declarations(&mut policy.declared_marketplaces, layer);
            match layer.get("pluginSuggestionMarketplaces") {
                Some(Value::Array(names)) => {
                    policy.suggestion_marketplaces = names
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                        .collect();
                }
                Some(_) => policy.suggestion_marketplaces.clear(),
                None => {}
            }
            if let Some(value) = layer.get("disableSideloadFlags") {
                policy.disable_sideload_flags = match value {
                    Value::Null | Value::Bool(false) => false,
                    Value::String(value) if value == "false" => false,
                    _ => true,
                };
            }
            if let Some(entries) = layer.get("enabledPlugins").and_then(Value::as_object) {
                policy
                    .enabled_plugins
                    .extend(entries.iter().filter_map(|(id, enabled)| {
                        let (name, origin) = id.split_once('@')?;
                        (!name.is_empty() && !origin.is_empty() && !origin.contains('@'))
                            .then_some((id.clone(), enabled.as_bool()?))
                    }));
            }
            match layer.get("strictPluginOnlyCustomization") {
                Some(Value::Bool(locked)) => {
                    policy.global_customization_lock = *locked;
                    policy.locked_customization.clear();
                }
                Some(Value::Array(locked)) => {
                    policy.global_customization_lock = false;
                    policy.locked_customization.extend(
                        locked
                            .iter()
                            .filter_map(Value::as_str)
                            .filter_map(Customization::parse),
                    );
                }
                Some(value) => {
                    policy.global_customization_lock = !value.is_null();
                    policy.locked_customization.clear();
                }
                None => {}
            }
        }
        policy
    }
}
