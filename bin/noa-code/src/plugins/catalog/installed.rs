use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use noa_code_agent::InstructionSources;
use noa_code_tools::{LocalPlugin, PermissionRules};
use serde_json::{Map, Value, json};

use super::super::{
    Entry, Installation, LoadedPlugin, LocalMarketplacePlugin, SEED_DIR_FIELD, Scope,
    cached_marketplace_entry, command, installed_plugin_with, local_marketplace_plugin, manage,
    plugin_id, read_registry, seed_cached_plugin,
};
use super::Catalog;
use crate::settings::{Settings, managed::PluginPolicy};

struct RegistryLoad<'a> {
    root: &'a Path,
    cwd: &'a Path,
    sources: InstructionSources,
    settings: &'a Settings,
    policy: &'a PluginPolicy,
    rules: &'a PermissionRules,
    trust_workspace: bool,
    hooks_only: bool,
    marketplaces: Map<String, Value>,
    manifests: BTreeMap<String, Option<manage::MarketplaceDocument>>,
    loaded: Vec<LoadedPlugin>,
}

impl RegistryLoad<'_> {
    fn market_entry(&mut self, id: &str) -> Option<&Value> {
        let (name, market) = plugin_id(id)?;
        cached_marketplace_entry(
            &mut self.manifests,
            self.root,
            market,
            self.marketplaces.get(market)?,
            name,
            self.rules,
        )
    }

    fn entry_dependencies(&mut self, id: &str) -> Option<Value> {
        if self.hooks_only {
            return None;
        }
        self.market_entry(id)?.get("dependencies").cloned()
    }

    fn enabled_plugin(
        &self,
        registration: &Value,
        market: &str,
        name: &str,
    ) -> Result<Option<(LocalPlugin, Option<String>, bool)>, String> {
        let (policy, rules, hooks_only) = (self.policy, self.rules, self.hooks_only);
        let seed_loaded = if let Some(seed_dir) = registration[SEED_DIR_FIELD].as_str() {
            seed_cached_plugin(
                Path::new(seed_dir),
                market,
                name,
                registration,
                policy,
                rules,
                hooks_only,
            )
        } else {
            Ok(None)
        };
        match seed_loaded {
            Ok(Some((plugin, version))) => Ok(Some((plugin, version, true))),
            Ok(None) => local_marketplace_plugin(registration, name, rules).and_then(|local| {
                let Some(LocalMarketplacePlugin {
                    directory: Some(path),
                    source,
                    entry,
                }) = local
                else {
                    return Ok(None);
                };
                LocalPlugin::load_marketplace(&path, name, Some(&entry), rules, hooks_only)
                    .map(|plugin| {
                        let version = plugin.version().map(str::to_owned);
                        Some((
                            plugin.with_skill_marketplace(
                                market,
                                &registration["source"],
                                source.into_os_string().into_string().ok(),
                            ),
                            version,
                            false,
                        ))
                    })
                    .map_err(|error| error.to_string())
            }),
            Err(error) => Err(error),
        }
    }
}

impl Catalog {
    pub(super) fn load_installed(
        &mut self,
        root: &Path,
        cwd: &Path,
        sources: InstructionSources,
        (settings, policy): (&Settings, &PluginPolicy),
        rules: &PermissionRules,
        trust_workspace: bool,
    ) -> Result<Vec<LoadedPlugin>, String> {
        let registry = read_registry(root, "installed_plugins.json", rules)?
            .unwrap_or_else(|| json!({"version":2,"plugins":{}}));
        if registry["version"] != 2 {
            return Err("Unsupported installed plugin registry version".into());
        }
        let installations = registry["plugins"]
            .as_object()
            .ok_or("Installed plugin registry needs a plugins object")?;
        let marketplaces = manage::effective_marketplaces(root, rules, policy)?;
        let first = self.entries.len();
        let mut load = RegistryLoad {
            root,
            cwd,
            sources,
            settings,
            policy,
            rules,
            trust_workspace,
            hooks_only: settings.safe_mode(),
            marketplaces,
            manifests: BTreeMap::new(),
            loaded: Vec::new(),
        };
        let mut applicable = BTreeSet::new();
        let mut registered = BTreeSet::new();
        for (id, records) in installations {
            if load.hooks_only && policy.plugin_state(id) != Some(true) {
                continue;
            }
            let Some(records) = records.as_array() else {
                self.errors
                    .push(format!("{id}: expected a list of installation records"));
                continue;
            };
            let (is_registered, is_applicable) = self.load_records(&mut load, id, records);
            if is_registered {
                registered.insert(id.as_str());
            }
            if is_applicable {
                applicable.insert(id.as_str());
            }
        }
        for id in settings.enabled_plugin_ids(trust_workspace, policy) {
            let forced = policy.plugin_state(id) == Some(true);
            if load.hooks_only && !forced {
                continue;
            }
            if registered.contains(id) && (!forced || applicable.contains(id)) {
                continue;
            }
            let Some((name, market)) = plugin_id(id) else {
                continue;
            };
            self.load_enabled(&mut load, id, (name, market), forced);
        }
        self.entries[first..].sort_by(|left, right| {
            left.id
                .cmp(&right.id)
                .then(left.install.scope.cmp(&right.install.scope))
        });
        Ok(load.loaded)
    }

    fn load_records(
        &mut self,
        load: &mut RegistryLoad<'_>,
        id: &str,
        records: &[Value],
    ) -> (bool, bool) {
        let (cwd, sources, policy) = (load.cwd, load.sources, load.policy);
        let mut installs: Vec<_> = records.iter().filter_map(Installation::parse).collect();
        if installs.len() != records.len() {
            self.errors
                .push(format!("{id}: invalid installation record"));
        }
        installs.retain(|install| {
            install.managed_enabled(id, policy, &load.marketplaces) != Some(false)
        });
        let is_registered = !installs.is_empty();
        let is_applicable = installs.iter().any(|install| install.applies(cwd, sources));
        let project_installed = installs
            .iter()
            .any(|install| install.scope == Scope::Project && install.applies(cwd, sources));
        let configured = load.settings.installed_plugin_enabled_with_policy(
            id,
            false,
            project_installed || load.trust_workspace,
            policy,
        ) || installs
            .iter()
            .any(|install| install.managed_enabled(id, policy, &load.marketplaces) == Some(true));
        let market_entry = load.market_entry(id).cloned();
        let is_command_source = installs
            .iter()
            .any(|install| install.command_source.is_some())
            || market_entry
                .as_ref()
                .is_some_and(command::is_command_source_entry);
        let policy_error = plugin_id(id)
            .and_then(|(_, market)| {
                policy
                    .check_marketplace(market, load.marketplaces.get(market))
                    .err()
            })
            .or_else(|| {
                (is_command_source && policy.command_plugin_sources_disabled())
                    .then(|| command::DISABLED_LOAD_ERROR.to_owned())
            });
        if configured && let Some(error) = &policy_error {
            self.errors.push(format!("{id}: {error}"));
        }
        let enabled = configured && policy_error.is_none();
        let selected = enabled
            .then(|| {
                installs
                    .iter()
                    .enumerate()
                    .filter(|(_, install)| install.applies(cwd, sources))
                    .max_by_key(|(_, install)| install.scope)
                    .map(|(index, _)| index)
            })
            .flatten();
        for (index, install) in installs.into_iter().enumerate() {
            let mut entry = Entry {
                id: id.to_owned(),
                install,
                enabled,
                locked: policy.plugin_state(id).is_some(),
                errors: policy_error.iter().cloned().collect(),
                read_from_folder: None,
                folder_version: None,
            };
            if Some(index) == selected {
                self.load_selected(load, &mut entry, market_entry.as_ref(), is_command_source);
            }
            self.entries.push(entry);
        }
        (is_registered, is_applicable)
    }

    fn load_selected(
        &mut self,
        load: &mut RegistryLoad<'_>,
        entry: &mut Entry,
        market_entry: Option<&Value>,
        is_command_source: bool,
    ) {
        let id = entry.id.as_str();
        if let Some(accepted) = &entry.install.command_source
            && let Some(market_entry) = market_entry
            && command::is_command_source_entry(market_entry)
            && let Ok(spec) = command::CommandSourceSpec::parse(&market_entry["source"])
            && !accepted.matches_spec(&spec)
        {
            let notice = format!(
                "Command plugin source changed to {:?} (mode: {}). Run `noa-code plugin update {id}` to review and apply the new command.",
                spec.command,
                spec.mode.as_str()
            );
            self.errors.push(format!("{id}: {notice}"));
            entry.errors.push(notice);
        }
        match installed_plugin_with(
            (load.root, load.cwd),
            id,
            &entry.install,
            &load.marketplaces,
            load.rules,
            &mut load.manifests,
            load.hooks_only,
        ) {
            Ok((plugin, in_place)) => {
                if in_place {
                    entry.read_from_folder = Some(plugin.root().to_owned());
                    entry.folder_version = plugin.version().map(str::to_owned);
                }
                let version =
                    if !in_place && !is_command_source && entry.install.version != "unknown" {
                        Some(entry.install.version.clone())
                    } else {
                        plugin.version().map(str::to_owned)
                    };
                let dependencies = load.entry_dependencies(id);
                load.loaded.push(LoadedPlugin::new(
                    id.to_owned(),
                    entry.install.scope,
                    version,
                    plugin,
                    dependencies.as_ref(),
                ));
            }
            Err(error) => {
                self.errors.push(format!("{id}: {error}"));
                entry.errors.push(error);
            }
        }
    }

    fn load_enabled(
        &mut self,
        load: &mut RegistryLoad<'_>,
        id: &str,
        (name, market): (&str, &str),
        forced: bool,
    ) {
        if let Err(error) = load
            .policy
            .check_marketplace(market, load.marketplaces.get(market))
        {
            self.errors.push(format!("{id}: {error}"));
            return;
        }
        let Some(registration) = load.marketplaces.get(market) else {
            return;
        };
        let plugin = load.enabled_plugin(registration, market, name);
        match plugin {
            Ok(Some((plugin, version, from_seed))) => {
                let scope = if forced {
                    Scope::Managed
                } else {
                    Scope::Project
                };
                if forced || from_seed {
                    self.entries.push(Entry {
                        id: id.to_owned(),
                        install: Installation {
                            scope,
                            version: version.clone().unwrap_or_else(|| "unknown".into()),
                            install_path: plugin.root().to_owned(),
                            project_path: None,
                            installed_at: None,
                            last_updated: None,
                            managed_enabled_by: None,
                            command_source: None,
                        },
                        enabled: true,
                        locked: forced,
                        errors: Vec::new(),
                        read_from_folder: Some(plugin.root().to_owned()),
                        folder_version: version.clone(),
                    });
                }
                let dependencies = load.entry_dependencies(id);
                load.loaded.push(LoadedPlugin::new(
                    id.to_owned(),
                    scope,
                    version,
                    plugin,
                    dependencies.as_ref(),
                ));
            }
            Ok(None) => {}
            Err(error) => self.errors.push(format!("{id}: {error}")),
        }
    }
}
