use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

use noa_code_tools::LocalPlugin;
use serde_json::{Map, Value, json};

use super::super::dependencies::Dependency;
use super::super::{LocalMarketplacePlugin, installed_plugin, local_marketplace_plugin};
use super::{
    Installation, MarketplaceDocument, Scope, Store, ToggleFailure, WriteScope,
    marketplace_document, marketplace_entry, plugin_id,
};

type ScopeValues<'a> = &'a [(WriteScope, Value)];

impl Store<'_> {
    pub(super) fn plan_enable(
        self,
        id: &str,
        selected: &Installation,
        scope: WriteScope,
        scopes: ScopeValues<'_>,
        installed: &Map<String, Value>,
    ) -> Result<Vec<(String, Option<bool>)>, ToggleFailure> {
        let root = self
            .registry_root()?
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let markets = self.catalog()?;
        let mut loader = DependencyLoader {
            store: self,
            root: &root,
            markets: &markets,
            documents: BTreeMap::new(),
        };
        let PluginDependencies {
            version, children, ..
        } = loader
            .load(id, Some(selected), false)?
            .ok_or_else(|| format!("Cannot load plugin {id}"))?;
        let mut queue = VecDeque::from(children);
        let mut versions = BTreeMap::from([(id.to_owned(), Some(version))]);
        let mut missing = Vec::new();
        let mut blocked = Vec::new();
        let mut changes = Vec::new();
        let policy = self.marketplace_policy()?;
        while let Some(dependency) = queue.pop_front() {
            let target = &dependency.id;
            if !versions.contains_key(target) {
                let record = installed
                    .get(target)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Installation::parse)
                    .filter(|record| record.applies(self.cwd, self.sources))
                    .filter(|record| {
                        record.managed_enabled(target, &policy, &markets) != Some(false)
                    })
                    .max_by_key(|record| record.scope);
                let forced = policy
                    .plugin_state(target)
                    .or_else(|| record.as_ref()?.managed_enabled(target, &policy, &markets));
                let settings: Vec<_> = forced
                    .map(|enabled| (Scope::Managed, enabled))
                    .into_iter()
                    .chain(scopes.iter().filter_map(|(scope, value)| {
                        Some((
                            scope.record_scope(),
                            value["enabledPlugins"][target].as_bool()?,
                        ))
                    }))
                    .collect();
                if forced == Some(false) {
                    return Err(ToggleFailure {
                        message: format!("Dependency {target} is disabled by managed settings"),
                        details: json!({"failureCode":"dependency_blocked","dependencies":[target]}),
                    });
                }
                let in_place = !settings.is_empty() && !installed.contains_key(target);
                if let Some(PluginDependencies {
                    managed,
                    version,
                    children,
                }) = loader.load(target, record.as_ref(), in_place)?
                {
                    let write_scope = scope.record_scope();
                    let previous = settings
                        .iter()
                        .find(|(defined, _)| *defined == write_scope)
                        .map(|(_, value)| *value);
                    let effective = settings.first().copied();
                    if managed && !effective.is_some_and(|(_, enabled)| enabled) {
                        return Err(ToggleFailure {
                            message: format!(
                                "Dependency {target} is managed and cannot be enabled"
                            ),
                            details: json!({"failureCode":"dependency_blocked","dependencies":[target]}),
                        });
                    }
                    if let Some((higher, false)) = effective
                        && higher > write_scope
                    {
                        blocked.push((target.clone(), higher));
                    } else if !managed && forced.is_none() && previous != Some(true) {
                        changes.push((target.clone(), previous));
                    }
                    versions.insert(target.clone(), Some(version));
                    queue.extend(children);
                } else {
                    missing.push(target.clone());
                    versions.insert(target.clone(), None);
                }
            }
            if let Some(version) = &versions[target] {
                match dependency.matches_version(version.as_deref()) {
                    Ok(true) => {}
                    Ok(false) => {
                        let required = dependency.version.as_deref().expect("version constraint");
                        return Err(ToggleFailure {
                            message: format!(
                                "Dependency {target} requires {required}, but its installed version is {}",
                                version.as_deref().unwrap_or("unknown"),
                            ),
                            details: json!({"failureCode":"dependency_version_mismatch","dependencies":[target]}),
                        });
                    }
                    Err(error) => return Err(format!("Dependency {target}: {error}").into()),
                }
            }
        }
        let (name, _) = plugin_id(id).expect("validated plugin id");
        if !missing.is_empty() {
            return Err(missing_dependencies(name, &missing));
        }
        if !blocked.is_empty() {
            return Err(disabled_dependencies(name, &blocked));
        }
        Ok(changes)
    }
}

struct DependencyLoader<'a> {
    store: Store<'a>,
    root: &'a Path,
    markets: &'a Map<String, Value>,
    documents: BTreeMap<String, Option<MarketplaceDocument>>,
}

struct PluginDependencies {
    managed: bool,
    version: Option<String>,
    children: Vec<Dependency>,
}

impl DependencyLoader<'_> {
    fn load(
        &mut self,
        id: &str,
        install: Option<&Installation>,
        in_place: bool,
    ) -> Result<Option<PluginDependencies>, String> {
        if install.is_none() && !in_place {
            return Ok(None);
        }
        let (name, market) = plugin_id(id).ok_or("Expected a marketplace plugin ID")?;
        self.store
            .check_registered_marketplace(market, self.markets.get(market))
            .map_err(|error| error.message)?;
        let Some(registration) = self.markets.get(market) else {
            return if install.is_some() {
                Err(format!("Marketplace {market} not found"))
            } else {
                Ok(None)
            };
        };
        let (plugin, version, managed) = if let Some(install) = install {
            let (plugin, in_place) = installed_plugin(
                (self.root, self.store.cwd),
                id,
                install,
                self.markets,
                self.store.rules,
            )
            .map_err(|error| format!("Cannot load plugin {id}: {error}"))?;
            let version =
                (!in_place && install.command_source.is_none() && install.version != "unknown")
                    .then(|| install.version.clone())
                    .or_else(|| plugin.version().map(str::to_owned));
            (plugin, version, install.scope == Scope::Managed)
        } else {
            let Some(LocalMarketplacePlugin {
                directory: Some(directory),
                entry,
                ..
            }) = local_marketplace_plugin(registration, name, self.store.rules)?
            else {
                return Ok(None);
            };
            let plugin = LocalPlugin::load_marketplace(
                &directory,
                name,
                Some(&entry),
                self.store.rules,
                false,
            )
            .map_err(|error| format!("Cannot load plugin {id}: {error}"))?;
            let version = plugin.version().map(str::to_owned);
            (plugin, version, false)
        };
        if !self.documents.contains_key(market) {
            let document = marketplace_document(self.root, registration, self.store.rules)?;
            self.documents.insert(market.to_owned(), document);
        }
        let entry = self.documents[market]
            .as_ref()
            .and_then(|document| marketplace_entry(&document.manifest, name).ok())
            .and_then(|entry| entry.get("dependencies"));
        let children = Dependency::declared(entry, plugin.dependencies(), market)
            .map_err(|error| format!("Cannot check dependencies of {id}: {error}"))?;
        Ok(Some(PluginDependencies {
            managed,
            version,
            children,
        }))
    }
}

fn missing_dependencies(name: &str, dependencies: &[String]) -> ToggleFailure {
    let commands = dependencies
        .iter()
        .map(|id| format!("noa-code plugin install {id}"))
        .collect::<Vec<_>>()
        .join(" && ");
    let reason = if dependencies.len() == 1 {
        "which is not installed. Install it first"
    } else {
        "which are not installed. Install them first"
    };
    ToggleFailure {
        message: format!(
            "{name} depends on {}, {reason}: {commands}",
            dependencies.join(", ")
        ),
        details: json!({"failureCode":"dependency_missing","dependencies":dependencies}),
    }
}

fn disabled_dependencies(name: &str, dependencies: &[(String, Scope)]) -> ToggleFailure {
    let display = dependencies
        .iter()
        .map(|(id, scope)| format!("{id} ({} scope)", scope.label()))
        .collect::<Vec<_>>()
        .join(", ");
    let (_, first_scope) = dependencies[0];
    let reason = if dependencies.len() == 1 {
        "which is disabled there. Enable it at that scope"
    } else if dependencies.iter().all(|(_, scope)| *scope == first_scope) {
        "which are disabled there. Enable them at that scope"
    } else {
        "which are disabled there. Enable them at the listed scopes"
    };
    let scope_hint = if dependencies.iter().all(|(_, scope)| *scope == first_scope) {
        format!(
            ", or use --scope {} to write where the override lives",
            first_scope.label()
        )
    } else {
        String::new()
    };
    let ids: Vec<_> = dependencies.iter().map(|(id, _)| id).collect();
    ToggleFailure {
        message: format!("{name} depends on {display}, {reason}{scope_hint}."),
        details: json!({"failureCode":"dependency_disabled","dependencies":ids}),
    }
}
