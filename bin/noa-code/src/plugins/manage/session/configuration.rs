use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use noa_code_tools::LocalPlugin;
use serde_json::{Map, Value};

use super::super::{Installation, Store, WriteScope, plugin_id};
use crate::plugins::{
    InstalledPlugin, cached_marketplace_entry, cached_plugin_directory, installed_plugin,
    local_marketplace_plugin, read_registry,
};
use crate::settings::{Settings, update_settings_file};

const FAVORITES: &str = ".noa-code-plugin-favorites.json";

impl<'a> Store<'a> {
    fn favorites_directory(self) -> Result<&'a Path, String> {
        let directory = self
            .config
            .filter(|_| self.sources.user)
            .ok_or("Plugin favorites require user settings")?;
        if !self.rules.permits_context_file(&directory.join(FAVORITES)) {
            return Err("Cannot access the plugin favorites file".into());
        }
        Ok(directory)
    }

    pub(crate) fn favorites(self) -> Result<BTreeSet<String>, String> {
        let directory = match self.favorites_directory()?.canonicalize() {
            Ok(directory) => directory,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeSet::new());
            }
            Err(error) => return Err(format!("Cannot open plugin favorites: {error}")),
        };
        match read_registry(&directory, FAVORITES, self.rules)? {
            None => Ok(BTreeSet::new()),
            Some(Value::Object(entries)) => Ok(entries
                .into_iter()
                .filter_map(|(id, favorite)| (favorite == true).then_some(id))
                .collect()),
            Some(_) => Err("Expected a JSON object in the plugin favorites file".into()),
        }
    }

    pub(crate) fn toggle_favorite(self, id: &str) -> Result<(), String> {
        update_settings_file(self.favorites_directory()?, FAVORITES, |entries| {
            if entries.get(id).and_then(Value::as_bool) == Some(true) {
                entries.remove(id);
            } else {
                entries.insert(id.to_owned(), Value::Bool(true));
            }
            Ok(())
        })
        .map_err(|error| format!("Cannot save plugin favorites: {error}"))
    }

    pub(crate) fn installed_descriptions(
        self,
        entries: &[InstalledPlugin],
        settings: &'a Settings,
    ) -> Vec<Option<String>> {
        let policy = &settings.managed_plugins;
        let store = self.with_managed(policy);
        let markets = store.catalog().unwrap_or_default();
        let root = store
            .registry_root()
            .ok()
            .and_then(|root| root.canonicalize().ok());
        let mut documents = BTreeMap::new();
        let read_description = |path: &Path, name: &str| {
            LocalPlugin::manifest_description(path, name, store.rules)
                .ok()
                .flatten()
                .filter(|description| !description.trim().is_empty())
        };
        entries
            .iter()
            .map(|entry| {
                let id = &entry.id;
                if policy.plugin_state(id) == Some(false) {
                    return None;
                }
                if let Some((name, "inline" | "skills-dir")) = id.split_once('@') {
                    return read_description(&entry.install_path, name);
                }
                let (name, market) = plugin_id(id)?;
                let registration = markets.get(market)?;
                policy.check_marketplace(market, Some(registration)).ok()?;
                let root = root.as_deref()?;
                cached_marketplace_entry(
                    &mut documents,
                    root,
                    market,
                    registration,
                    name,
                    store.rules,
                )
                .and_then(|entry| entry["description"].as_str())
                .filter(|description| !description.trim().is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    let local = local_marketplace_plugin(registration, name, store.rules).ok()?;
                    let path = match local.and_then(|local| local.directory) {
                        Some(path) => path,
                        None => cached_plugin_directory(
                            root,
                            &entry.install_path,
                            name,
                            market,
                            registration,
                            store.rules,
                        )
                        .ok()?,
                    };
                    read_description(&path, name)
                })
            })
            .collect()
    }

    pub(crate) fn configuration_plugin(
        self,
        entry: &InstalledPlugin,
        settings: &'a Settings,
    ) -> Result<noa_code_tools::LocalPlugin, String> {
        let store = self.with_managed(&settings.managed_plugins);
        let mut plugin = if let Some((_, market)) = plugin_id(&entry.id) {
            let markets = store.catalog()?;
            store
                .check_registered_marketplace(market, markets.get(market))
                .map_err(|error| error.message)?;
            let installed = store.installations()?;
            let installation = installed
                .get(&entry.id)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Installation::parse)
                .find(|record| {
                    record.install_path == entry.install_path
                        && record.applies(store.cwd, store.sources)
                })
                .ok_or("Plugin installation changed. Open its details again.")?;
            let root = store
                .registry_root()?
                .canonicalize()
                .map_err(|error| error.to_string())?;
            installed_plugin(
                (&root, store.cwd),
                &entry.id,
                &installation,
                &markets,
                store.rules,
            )?
            .0
        } else {
            noa_code_tools::LocalPlugin::load_installed(&entry.install_path, &entry.id, store.rules)
                .map_err(|error| error.to_string())?
        };
        plugin.apply_user_config(&store.plugin_option_values(&entry.id, settings)?);
        Ok(plugin)
    }

    pub(crate) fn managed_plugin_options(
        self,
        id: &str,
        settings: &'a Settings,
    ) -> Result<Option<Map<String, Value>>, String> {
        Ok(self
            .with_managed(&settings.managed_plugins)
            .marketplace_policy()?
            .plugin_options(id)
            .cloned())
    }

    pub(in crate::plugins) fn plugin_option_values(
        self,
        id: &str,
        settings: &'a Settings,
    ) -> Result<Map<String, Value>, String> {
        let mut values = settings.plugin_option_values(id);
        if let Some(managed) = self.managed_plugin_options(id, settings)? {
            values.extend(managed);
        }
        Ok(values)
    }

    pub(crate) fn save_plugin_options(
        self,
        entry: &InstalledPlugin,
        changes: Map<String, Value>,
        settings: &'a Settings,
    ) -> Result<bool, String> {
        if changes.is_empty() {
            return Ok(false);
        }
        let id = &entry.id;
        let _mutation = plugin_id(id).map(|_| self.lock_mutations()).transpose()?;
        let plugin = self.configuration_plugin(entry, settings)?;
        let managed = self.managed_plugin_options(id, settings)?;
        for (key, value) in &changes {
            if managed
                .as_ref()
                .is_some_and(|options| options.contains_key(key))
            {
                return Err(format!(
                    "Plugin option {key:?} is managed by your organization"
                ));
            }
            plugin
                .validate_public_option(key, value)
                .map_err(str::to_owned)?;
        }
        let mut changed = false;
        self.change_setting(WriteScope::User, "pluginConfigs", |configs| {
            let config = super::super::entry_object(configs, id)?;
            let options = super::super::entry_object(config, "options")?;
            changed = changes
                .iter()
                .any(|(key, value)| options.get(key) != Some(value));
            options.extend(changes);
            Ok(())
        })?;
        Ok(changed)
    }
}
