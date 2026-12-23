use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::{Settings, managed};

impl Settings {
    pub(crate) fn mcp_channel_policy(&self) -> crate::mcp::channels::Policy {
        let (_, layers) = self.managed_plugins.configuration();
        crate::mcp::channels::Policy::managed(&layers)
    }

    pub fn plugin_enabled(&self, id: &str, default: bool) -> bool {
        self.installed_plugin_enabled(id, default, false)
    }

    pub(crate) fn plugin_option_values(&self, id: &str) -> Map<String, Value> {
        self.plugin_option_values_with_policy(id, &self.managed_plugins)
    }

    pub(crate) fn plugin_option_values_with_policy(
        &self,
        id: &str,
        policy: &managed::PluginPolicy,
    ) -> Map<String, Value> {
        let mut values = self.plugin_configs.get(id).cloned().unwrap_or_default();
        if let Some(managed) = policy.plugin_options(id) {
            values.extend(managed.clone());
        }
        values
    }

    pub fn installed_plugin_enabled(&self, id: &str, default: bool, trust_workspace: bool) -> bool {
        self.installed_plugin_enabled_with_policy(
            id,
            default,
            trust_workspace,
            &self.managed_plugins,
        )
    }

    pub(crate) fn installed_plugin_enabled_with_policy(
        &self,
        id: &str,
        default: bool,
        trust_workspace: bool,
        policy: &managed::PluginPolicy,
    ) -> bool {
        if let Some(enabled) = policy.plugin_state(id) {
            return enabled;
        }
        self.plugin_layers
            .iter()
            .rev()
            .find_map(|(workspace, entries)| {
                entries
                    .get(id)?
                    .as_bool()
                    .filter(|enabled| !enabled || !workspace || trust_workspace)
            })
            .unwrap_or(default)
    }

    pub(super) fn collect_plugins(&mut self, settings: &Map<String, Value>, workspace: bool) {
        if let Some(entries) = settings.get("enabledPlugins").and_then(Value::as_object) {
            self.plugin_layers.push((workspace, entries.clone()));
        }
    }

    pub(super) fn collect_marketplaces(&mut self, settings: &Map<String, Value>, workspace: bool) {
        if let Some(entries) = settings
            .get("extraKnownMarketplaces")
            .and_then(Value::as_object)
        {
            let preferences = entries
                .iter()
                .filter_map(|(name, entry)| {
                    Some((name.to_owned(), entry.get("autoUpdate")?.as_bool()?))
                })
                .collect();
            self.marketplace_layers.push((workspace, preferences));
        }
    }

    pub(crate) fn marketplace_auto_update(
        &self,
        name: &str,
        trust_workspace: bool,
    ) -> Option<bool> {
        self.managed_plugins
            .declared_marketplaces()
            .get(name)
            .and_then(|declaration| declaration.auto_update)
            .or_else(|| {
                self.marketplace_layers
                    .iter()
                    .rev()
                    .filter(|(workspace, _)| !workspace || trust_workspace)
                    .find_map(|(_, entries)| entries.get(name).copied())
            })
    }

    pub(crate) fn plugin_auto_updates_enabled(&self) -> bool {
        let enabled = |key| {
            std::env::var(key)
                .ok()
                .as_deref()
                .or_else(|| self.configured_environment(key))
                == Some("1")
        };
        enabled("FORCE_AUTOUPDATE_PLUGINS")
            || ![
                "DISABLE_UPDATES",
                "DISABLE_AUTOUPDATER",
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
            ]
            .into_iter()
            .any(enabled)
    }

    pub(crate) fn enabled_plugin_ids<'a>(
        &'a self,
        trust_workspace: bool,
        policy: &'a managed::PluginPolicy,
    ) -> impl Iterator<Item = &'a str> {
        let mut plugins = BTreeMap::new();
        for (workspace, entries) in &self.plugin_layers {
            for (id, enabled) in entries {
                if let Some(enabled) = enabled
                    .as_bool()
                    .filter(|enabled| !enabled || !workspace || trust_workspace)
                {
                    plugins.insert(id.as_str(), enabled);
                }
            }
        }
        plugins.extend(policy.plugin_states());
        plugins
            .into_iter()
            .filter_map(|(id, enabled)| enabled.then_some(id))
    }

    pub(crate) fn mod_order(&self) -> crate::mods::ModOrder {
        if let Some(order) = self.managed_plugins.mod_order() {
            return order;
        }
        let personal = self.personal_layer.and_then(|index| self.layers.get(index));
        let list = |key| {
            personal
                .and_then(|layer| crate::mods::ModOrder::lists(layer, key))
                .unwrap_or_default()
        };
        crate::mods::ModOrder {
            managed: false,
            prepend: list(crate::mods::PREPEND_PLUGINS),
            append: list(crate::mods::APPEND_PLUGINS),
        }
    }
}
