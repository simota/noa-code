use std::collections::{BTreeMap, BTreeSet};

use noa_code_tools::LocalPlugin;
use serde_json::Value;

use super::super::{Dependency, Scope, plugin_id};
use super::Catalog;

pub(in crate::plugins) fn dependency_summary(names: &[String]) -> String {
    if names.is_empty() {
        return String::new();
    }
    let noun = if names.len() == 1 {
        "dependency"
    } else {
        "dependencies"
    };
    format!(" (+ {} {noun}: {})", names.len(), names.join(", "))
}

#[derive(Default)]
pub struct DependencyReload {
    pub(in crate::plugins) added: Vec<String>,
    pub errors: Vec<String>,
}

impl DependencyReload {
    pub fn summary(&self) -> String {
        dependency_summary(&self.added)
    }
}

pub(in crate::plugins) struct LoadedPlugin {
    pub(in crate::plugins) id: String,
    pub(in crate::plugins) scope: Scope,
    pub(in crate::plugins) version: Option<String>,
    pub(in crate::plugins) plugin: LocalPlugin,
    pub(in crate::plugins) dependencies: Result<Vec<Dependency>, String>,
}

impl LoadedPlugin {
    pub(in crate::plugins) fn new(
        id: String,
        scope: Scope,
        version: Option<String>,
        plugin: LocalPlugin,
        entry: Option<&Value>,
    ) -> Self {
        let market = id.split_once('@').expect("plugin identifier").1;
        let dependencies = Dependency::declared(entry, plugin.dependencies(), market);
        let plugin = plugin.with_id(id.clone());
        Self {
            id,
            scope,
            version,
            plugin,
            dependencies,
        }
    }
}

impl Catalog {
    pub(super) fn filter_dependencies(&mut self, loaded: Vec<LoadedPlugin>) {
        let by_id: BTreeMap<_, _> = loaded
            .iter()
            .map(|plugin| (plugin.id.as_str(), plugin))
            .collect();
        let mut failed = BTreeMap::new();
        for plugin in &loaded {
            if let Ok(dependencies) = &plugin.dependencies {
                for dependency in dependencies {
                    let (name, _) = dependency
                        .id
                        .split_once('@')
                        .expect("validated dependency id");
                    let inline = format!("{name}@inline");
                    let target = if by_id.contains_key(inline.as_str()) {
                        &inline
                    } else {
                        &dependency.id
                    };
                    if target != &plugin.id {
                        self.reverse_dependencies.add(target, &plugin.id);
                    }
                }
            }
            if matches!(plugin.scope, Scope::User | Scope::Project | Scope::Local)
                && self.entries.iter().any(|entry| {
                    entry.id == plugin.id && entry.install.scope == plugin.scope && entry.enabled
                })
                && plugin.dependencies.as_ref().is_ok_and(|dependencies| {
                    dependencies.iter().any(|dependency| {
                        let Some((name, _)) = plugin_id(&dependency.id) else {
                            return false;
                        };
                        let inline = format!("{name}@inline");
                        !by_id.contains_key(dependency.id.as_str())
                            && !by_id.contains_key(inline.as_str())
                            && !self.entries.iter().any(|entry| {
                                (entry.id == dependency.id || entry.id == inline) && !entry.enabled
                            })
                    })
                })
            {
                self.reload_dependencies
                    .push((plugin.id.clone(), plugin.scope));
            }
        }
        loop {
            let mut changed = false;
            for plugin in &loaded {
                if failed.contains_key(plugin.id.as_str()) {
                    continue;
                }
                let result = plugin
                    .dependencies
                    .as_ref()
                    .map_err(Clone::clone)
                    .and_then(|deps| self.check_dependencies(deps, &by_id, &failed));
                if let Err(error) = result {
                    changed = true;
                    failed.insert(plugin.id.as_str(), error);
                }
            }
            if !changed {
                break;
            }
        }
        for plugin in &loaded {
            if let Some(error) = failed.get(plugin.id.as_str()) {
                self.errors.push(format!("{}: {error}", plugin.id));
                if let Some(entry) = self
                    .entries
                    .iter_mut()
                    .find(|entry| entry.id == plugin.id && entry.install.scope == plugin.scope)
                {
                    entry.errors.push(error.clone());
                }
            }
        }
        let failed: BTreeSet<_> = failed.into_keys().map(str::to_owned).collect();
        (self.active, self.active_sources) = loaded
            .into_iter()
            .filter(|plugin| !failed.contains(&plugin.id))
            .map(|plugin| (plugin.plugin, plugin.id))
            .unzip();
    }

    fn check_dependencies(
        &self,
        deps: &[Dependency],
        by_id: &BTreeMap<&str, &LoadedPlugin>,
        failed: &BTreeMap<&str, String>,
    ) -> Result<(), String> {
        for dependency in deps {
            let id = dependency.id.as_str();
            let (name, _) = id.split_once('@').expect("validated dependency identifier");
            let inline = format!("{name}@inline");
            if by_id.contains_key(inline.as_str()) && !failed.contains_key(inline.as_str()) {
                continue;
            }
            if let Some(required) = by_id.get(id)
                && !failed.contains_key(id)
            {
                let version = required.version.as_deref();
                match dependency.matches_version(version) {
                    Ok(true) => continue,
                    Ok(false) => {
                        return Err(format!(
                            "Requires {id:?} {}, installed {}",
                            dependency.version.as_deref().expect("constraint"),
                            version.unwrap_or("unknown"),
                        ));
                    }
                    Err(error) => {
                        return Err(format!(
                            "Cannot check the version of dependency {id:?}: {error}"
                        ));
                    }
                }
            }
            let cause = if failed.contains_key(id) || failed.contains_key(inline.as_str()) {
                "could not be loaded"
            } else if self
                .entries
                .iter()
                .any(|entry| (entry.id == id || entry.id == inline) && !entry.enabled)
            {
                "is disabled — enable it or remove the dependency"
            } else {
                "is not installed"
            };
            return Err(format!("Dependency {id:?} {cause}"));
        }
        Ok(())
    }
}
