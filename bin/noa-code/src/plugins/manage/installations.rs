use std::io;

use serde_json::{Map, Value};

use super::{
    DependencyMetadata, Installation, Scope, Store, WriteScope, install, marketplace_document,
    marketplace_entry, plugin_id,
};
use crate::plugins::{DependencyReload, details, installed_plugin};
use crate::settings::Settings;

impl<'a> Store<'a> {
    pub(in crate::plugins) async fn reload_dependencies(
        self,
        candidates: &[(String, Scope)],
        settings: &Settings,
        trust_workspace: bool,
    ) -> DependencyReload {
        let mut result = DependencyReload::default();
        if candidates.is_empty() {
            return result;
        }
        let input = self.lock_mutations().and_then(|lock| {
            Ok((
                lock,
                self.registry_root()?,
                self.catalog()?,
                self.installations()?,
            ))
        });
        let (_lock, root, markets, installed) = match input {
            Ok(input) => input,
            Err(error) => {
                result.errors.push(error);
                return result;
            }
        };
        for (id, scope) in candidates {
            let Some(write_scope) = WriteScope::from_record(*scope) else {
                continue;
            };
            let trust_workspace = trust_workspace || *scope == Scope::Project;
            if !settings.installed_plugin_enabled(id, false, trust_workspace) {
                continue;
            }
            let outcome = async {
                let (_, _, current) = self.find_installation(&installed, id, Some(write_scope))?;
                let (name, market) = plugin_id(id).ok_or("Invalid plugin ID")?;
                self.check_registered_marketplace(market, markets.get(market))
                    .map_err(|error| error.message)?;
                let registration = markets
                    .get(market)
                    .ok_or_else(|| format!("Marketplace {market} not found"))?;
                let (plugin, _) =
                    installed_plugin((&root, self.cwd), id, &current, &markets, self.rules)?;
                let document = marketplace_document(&root, registration, self.rules)?;
                let metadata = document.map_or_else(DependencyMetadata::default, |document| {
                    let entry = marketplace_entry(&document.manifest, name).ok();
                    DependencyMetadata::from_marketplace(&document.manifest, entry)
                });
                install::reconcile(
                    self,
                    &markets,
                    id,
                    write_scope,
                    &metadata,
                    plugin.dependencies(),
                    install::DependencyPolicy {
                        settings,
                        trust_workspace,
                        network_disabled: false,
                    },
                )
                .await
            }
            .await;
            match outcome {
                Ok(resolution) => {
                    let (added, warnings) = resolution.into_parts();
                    result.added.extend(added);
                    result.errors.extend(
                        warnings
                            .into_iter()
                            .map(|warning| format!("{id}: {warning}")),
                    );
                }
                Err(error) => result.errors.push(format!("{id}: {error}")),
            }
        }
        result
    }

    pub(super) fn find_installation<'b>(
        self,
        installed: &'b Map<String, Value>,
        plugin: &str,
        scope: Option<WriteScope>,
    ) -> Result<(&'b str, &'b Value, Installation), String> {
        self.find_installation_optional(installed, plugin, scope)?
            .ok_or_else(|| format!("Plugin {plugin} is not installed at the requested scope"))
    }

    pub(super) fn find_installation_optional<'b>(
        self,
        installed: &'b Map<String, Value>,
        plugin: &str,
        scope: Option<WriteScope>,
    ) -> Result<Option<(&'b str, &'b Value, Installation)>, String> {
        let mut matches = installed
            .iter()
            .filter(|(id, _)| {
                id.as_str() == plugin || plugin_id(id).is_some_and(|(name, _)| name == plugin)
            })
            .filter_map(|(id, records)| {
                let (record, chosen) = records
                    .as_array()?
                    .iter()
                    .filter_map(|record| Some((record, Installation::parse(record)?)))
                    .filter(|(_, record)| {
                        record.applies(self.cwd, self.sources)
                            && scope.is_none_or(|scope| scope.record_scope() == record.scope)
                    })
                    .max_by_key(|(_, record)| (record.scope != Scope::Managed, record.scope))?;
                Some((id.as_str(), record, chosen))
            });
        let matched = matches.next();
        if matches.next().is_some() {
            return Err("Plugin is in more than one marketplace. Specify name@marketplace.".into());
        }
        Ok(matched)
    }

    pub(in crate::plugins) fn installed_details(
        self,
        name: &str,
    ) -> Result<Option<details::Source>, String> {
        let root = match self.registry_root()?.canonicalize() {
            Ok(root) => root,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(format!("Cannot open the plugin registry: {error}")),
        };
        let installed = self.installations()?;
        let Some((id, _, install)) = self.find_installation_optional(&installed, name, None)?
        else {
            return Ok(None);
        };
        let (_, market) = plugin_id(id).ok_or("Invalid installed plugin ID")?;
        let marketplaces = self.catalog()?;
        self.check_registered_marketplace(market, marketplaces.get(market))
            .map_err(|error| error.message)?;
        let (plugin, in_place) =
            installed_plugin((&root, self.cwd), id, &install, &marketplaces, self.rules)?;
        let version = (install.version != "unknown").then_some(install.version);
        let version = if in_place {
            plugin.version().map(str::to_owned).or(version)
        } else {
            version
        };
        Ok(Some(details::Source {
            plugin,
            id: id.to_owned(),
            version,
        }))
    }

    pub(in crate::plugins) fn has_installation_in_scope(
        self,
        name: &str,
        scope: WriteScope,
    ) -> Result<bool, String> {
        let installed = self.installations()?;
        Ok(self
            .find_installation_optional(&installed, name, Some(scope))?
            .is_some())
    }
}
