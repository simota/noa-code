use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use noa_code_agent::InstructionSources;
use noa_code_tools::{InlinePlugin, LocalPlugin, PermissionRules};

use super::super::dependencies::ReverseDependencies;
use super::super::{
    Entry, Installation, LoadedPlugin, Scope, Store, plugin_id, registry_root, seed_directories,
    skills_dir,
};
use super::Catalog;
use crate::settings::{Settings, managed::PluginPolicy};

impl Catalog {
    pub fn discover(
        cwd: &Path,
        config: Option<&Path>,
        sources: InstructionSources,
        inline: &[PathBuf],
        settings: &Settings,
        rules: &PermissionRules,
        trust_workspace: bool,
    ) -> Self {
        Self::discover_with_mcp(
            cwd,
            config,
            sources,
            (inline, &BTreeSet::new()),
            settings,
            rules,
            trust_workspace,
        )
    }

    pub fn discover_with_mcp(
        cwd: &Path,
        config: Option<&Path>,
        sources: InstructionSources,
        (inline, skip_mcp): (&[PathBuf], &BTreeSet<PathBuf>),
        settings: &Settings,
        rules: &PermissionRules,
        trust_workspace: bool,
    ) -> Self {
        let mut catalog = Self {
            active: Vec::new(),
            errors: Vec::new(),
            notices: Vec::new(),
            active_sources: Vec::new(),
            reload_dependencies: Vec::new(),
            reverse_dependencies: ReverseDependencies::default(),
            entries: Vec::new(),
            inline_failures: Vec::new(),
        };
        let resolved_policy = catalog.resolve_managed_policy(cwd, config, sources, settings, rules);
        let policy = resolved_policy
            .as_ref()
            .unwrap_or(&settings.managed_plugins);
        let installed = catalog.load_registry(
            cwd,
            config,
            sources,
            (settings, policy),
            rules,
            trust_workspace,
        );
        let inline = if policy.sideload_flags_disabled() || settings.safe_mode() {
            &[]
        } else {
            inline
        };
        let is_required = |plugin: &LoadedPlugin| {
            plugin.scope == Scope::Managed || policy.plugin_state(&plugin.id) == Some(true)
        };
        let required_names: BTreeSet<_> = installed
            .iter()
            .filter(|plugin| is_required(plugin))
            .flat_map(|plugin| {
                [
                    plugin.plugin.name(),
                    plugin_id(&plugin.id).expect("marketplace plugin ID").0,
                ]
            })
            .collect();
        let inline_locked =
            |name: &str| policy.locks_plugin_name(name) || required_names.contains(name);
        let discovered = LocalPlugin::inspect_inline_with_mcp(
            inline,
            rules,
            |name, default| {
                !inline_locked(name) && settings.plugin_enabled(&format!("{name}@inline"), default)
            },
            skip_mcp,
        );
        catalog.errors.extend(discovered.errors);
        catalog.inline_failures = discovered.failures;
        let inline_entries: Vec<_> = discovered
            .listed
            .into_iter()
            .map(|entry| {
                let locked = inline_locked(&entry.name);
                catalog.inline_entry(entry, locked)
            })
            .collect();
        catalog.entries.splice(..0, inline_entries);
        let mut loaded: Vec<_> = discovered
            .active
            .into_iter()
            .map(|plugin| {
                LoadedPlugin::new(
                    format!("{}@inline", plugin.name()),
                    Scope::Session,
                    plugin.version().map(str::to_owned),
                    plugin,
                    None,
                )
            })
            .chain(installed)
            .collect();
        loaded.sort_by_key(|plugin| !is_required(plugin));
        let mut names = BTreeSet::new();
        loaded.retain(|plugin| names.insert(plugin.plugin.name().to_owned()));
        if !settings.bare()
            && !settings.safe_mode()
            && settings.managed_plugins.allows_skills_directory()
        {
            for (path, scope) in skills_dir::locations(cwd, config, sources, trust_workspace) {
                catalog.load_skills_directory(
                    (&path, scope),
                    cwd,
                    settings,
                    rules,
                    trust_workspace,
                    &mut loaded,
                );
            }
        }
        catalog.apply_loaded_settings(&mut loaded, settings, policy);
        catalog.filter_dependencies(loaded);
        catalog
    }

    fn resolve_managed_policy(
        &mut self,
        cwd: &Path,
        config: Option<&Path>,
        sources: InstructionSources,
        settings: &Settings,
        rules: &PermissionRules,
    ) -> Option<PluginPolicy> {
        if settings.bare() {
            return None;
        }
        match Store::new(cwd, config, sources, rules)
            .resolve_managed_renames(&settings.managed_plugins)
        {
            Ok(Some(policy)) => {
                for (old, target) in policy.renamed_plugins() {
                    if settings.managed_plugins.plugin_state(old) != Some(true) {
                        continue;
                    }
                    let (_, market) = plugin_id(old).expect("validated managed plugin ID");
                    let notice = match target {
                        Some(id) if policy.plugin_state(id) == Some(false) => {
                            format!("{old}: Replacement {id} is disabled by managed settings")
                        }
                        Some(id) => {
                            let (name, _) = plugin_id(id).expect("validated replacement plugin ID");
                            format!(
                                "{old}: Renamed to {name:?} in the {market:?} marketplace · Managed settings still use the former name"
                            )
                        }
                        None => format!(
                            "{old}: Removed from the {market:?} marketplace · Managed settings still use the former name"
                        ),
                    };
                    self.notices.push(notice);
                }
                Some(policy)
            }
            Err(error) => {
                self.errors.push(error);
                None
            }
            Ok(None) => None,
        }
    }

    fn load_registry(
        &mut self,
        cwd: &Path,
        config: Option<&Path>,
        sources: InstructionSources,
        (settings, policy): (&Settings, &PluginPolicy),
        rules: &PermissionRules,
        trust_workspace: bool,
    ) -> Vec<LoadedPlugin> {
        if settings.bare()
            || (settings.safe_mode() && !policy.plugin_states().any(|(_, enabled)| enabled))
        {
            return Vec::new();
        }
        let Some(root) = registry_root(config) else {
            return Vec::new();
        };
        let load = |catalog: &mut Self, root: &Path| {
            catalog
                .load_installed(
                    root,
                    cwd,
                    sources,
                    (settings, policy),
                    rules,
                    trust_workspace,
                )
                .unwrap_or_else(|error| {
                    catalog.errors.push(error);
                    Vec::new()
                })
        };
        match root.canonicalize() {
            Ok(root) if root.is_dir() => load(self, &root),
            Ok(_) => {
                self.errors
                    .push("Plugin registry is not a directory".into());
                Vec::new()
            }
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                if seed_directories().is_empty() {
                    Vec::new()
                } else {
                    load(self, &root)
                }
            }
            Err(error) => {
                self.errors
                    .push(format!("Cannot open the plugin registry: {error}"));
                Vec::new()
            }
        }
    }

    fn inline_entry(&mut self, entry: InlinePlugin, locked: bool) -> Entry {
        let mut errors: Vec<_> = entry.error.into_iter().collect();
        if locked {
            let error = format!(
                "--plugin-dir copy of {:?} ignored: plugin is locked by managed settings",
                entry.name
            );
            self.errors.push(error.clone());
            errors.push(error);
        }
        Entry {
            id: format!("{}@inline", entry.name),
            install: Installation {
                scope: Scope::Session,
                version: entry.version,
                install_path: entry.root,
                project_path: None,
                installed_at: None,
                last_updated: None,
                managed_enabled_by: None,
                command_source: None,
            },
            enabled: entry.enabled,
            locked,
            errors,
            read_from_folder: None,
            folder_version: None,
        }
    }

    fn apply_loaded_settings(
        &mut self,
        loaded: &mut [LoadedPlugin],
        settings: &Settings,
        policy: &PluginPolicy,
    ) {
        for plugin in loaded.iter_mut() {
            let issues = || {
                plugin
                    .plugin
                    .theme_issues()
                    .iter()
                    .map(String::as_str)
                    .chain(plugin.plugin.monitor_error())
            };
            self.errors
                .extend(issues().map(|issue| format!("{}: {issue}", plugin.id)));
            if let Some(entry) = self
                .entries
                .iter_mut()
                .find(|entry| entry.id == plugin.id && entry.install.scope == plugin.scope)
            {
                entry.errors.extend(issues().map(str::to_owned));
            }
            plugin
                .plugin
                .apply_user_config(&settings.plugin_option_values_with_policy(&plugin.id, policy));
        }
    }

    pub(super) fn load_skills_directory(
        &mut self,
        (path, scope): (&Path, Scope),
        cwd: &Path,
        settings: &Settings,
        rules: &PermissionRules,
        trust_workspace: bool,
        loaded: &mut Vec<LoadedPlugin>,
    ) {
        let directories = match skills_dir::directories(path, scope, rules) {
            Ok(directories) => directories,
            Err(error) => {
                self.errors.push(format!(
                    "Cannot read the {} skills directory: {error}",
                    scope.label()
                ));
                return;
            }
        };
        let (plugins, listed, errors) = LocalPlugin::discover_skills_directory(
            &directories,
            rules,
            scope == Scope::Project,
            |name, default| {
                settings.installed_plugin_enabled(
                    &format!("{name}@{}", skills_dir::ORIGIN),
                    default,
                    trust_workspace,
                )
            },
        );
        let mut plugins: BTreeMap<_, _> = plugins
            .into_iter()
            .map(|plugin| (plugin.name().to_owned(), plugin))
            .collect();
        self.errors.extend(errors);
        for entry in listed {
            let id = format!("{}@{}", entry.name, skills_dir::ORIGIN);
            let locked = settings.managed_plugins.plugin_state(&id).is_some();
            if scope == Scope::Project
                && let Some(same_name) = self
                    .entries
                    .iter()
                    .find(|known| known.id == id && known.install.scope == Scope::User)
            {
                self.errors.push(format!(
                    "{id} at {} is shadowed by the personal plugin at {}",
                    entry.root.display(),
                    same_name.install.install_path.display()
                ));
                continue;
            }
            let mut errors: Vec<_> = entry.error.into_iter().collect();
            if entry.enabled
                && errors.is_empty()
                && let Some(plugin) = plugins.remove(&entry.name)
            {
                if let Some(other) = loaded
                    .iter()
                    .find(|other| other.plugin.name() == entry.name)
                {
                    let error = format!("{} is already loaded as {}", entry.name, other.id);
                    self.errors.push(format!("{id}: {error}"));
                    errors.push(error);
                } else {
                    loaded.push(LoadedPlugin::new(
                        id.clone(),
                        scope,
                        plugin.version().map(str::to_owned),
                        plugin,
                        None,
                    ));
                }
            }
            self.entries.push(Entry {
                id,
                install: Installation {
                    scope,
                    version: entry.version,
                    install_path: entry.root,
                    project_path: (scope == Scope::Project).then(|| cwd.to_owned()),
                    installed_at: None,
                    last_updated: None,
                    managed_enabled_by: None,
                    command_source: None,
                },
                enabled: entry.enabled,
                locked,
                errors,
                read_from_folder: None,
                folder_version: None,
            });
        }
    }
}
