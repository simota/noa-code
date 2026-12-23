use super::super::command;
use super::super::refresh::install_refresh_disabled;
use super::super::{
    Installation, Scope, Store, marketplace_document, marketplace_entry, plugin_id,
};
use super::PluginUpdates;
use crate::settings::Settings;

impl<'a> Store<'a> {
    pub(crate) fn has_command_plugins(self, settings: &'a Settings) -> bool {
        if install_refresh_disabled(settings) {
            return false;
        }
        let store = self.with_managed(&settings.managed_plugins);
        let Ok(policy) = store.marketplace_policy() else {
            return false;
        };
        if policy.command_plugin_sources_disabled() {
            return false;
        }
        let Ok(installed) = store.installations() else {
            return false;
        };
        installed.values().any(|records| {
            records
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Installation::parse)
                .any(|record| {
                    record.applies(store.cwd, store.sources) && record.command_source.is_some()
                })
        })
    }

    pub(crate) async fn refresh_command_plugins(
        self,
        settings: &'a Settings,
        trust_workspace: bool,
        missing_only: bool,
    ) -> Result<PluginUpdates, String> {
        let mut report = PluginUpdates::default();
        if install_refresh_disabled(settings) {
            return Ok(report);
        }
        let store = self.with_managed(&settings.managed_plugins);
        let policy = store.marketplace_policy()?;
        if policy.command_plugin_sources_disabled() {
            return Ok(report);
        }
        let initial = store.installations()?;
        let has_candidate = initial.values().any(|records| {
            records
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Installation::parse)
                .any(|record| {
                    record.applies(store.cwd, store.sources)
                        && record.command_source.is_some()
                        && (!missing_only || !record.install_path.is_dir())
                })
        });
        if !has_candidate {
            return Ok(report);
        }
        let _mutation = store.lock_mutations()?;
        let policy = store.marketplace_policy()?;
        if policy.command_plugin_sources_disabled() {
            return Ok(report);
        }
        let store = store.with_managed(&policy);
        let root = store.registry_root()?;
        let markets = store.catalog()?;
        let installed = store.installations()?;
        for (id, records) in &installed {
            let Some((name, market)) = plugin_id(id) else {
                continue;
            };
            if policy.plugin_state(id) == Some(false) {
                continue;
            }
            let Some(registration) = markets.get(market) else {
                continue;
            };
            if policy
                .check_marketplace(market, Some(registration))
                .is_err()
            {
                continue;
            }
            let applicable: Vec<_> = records
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|record| Some((record, Installation::parse(record)?)))
                .filter(|(_, record)| {
                    record.applies(store.cwd, store.sources)
                        && record.command_source.is_some()
                        && (record.scope != Scope::Managed
                            || record
                                .managed_enabled(id, &policy, &markets)
                                .unwrap_or_else(|| policy.plugin_state(id) == Some(true)))
                })
                .collect();
            if applicable.is_empty() {
                continue;
            }
            let project_installed = applicable
                .iter()
                .any(|(_, record)| record.scope == Scope::Project);
            let enabled = settings.installed_plugin_enabled_with_policy(
                id,
                false,
                project_installed || trust_workspace,
                &policy,
            ) || applicable
                .iter()
                .any(|(_, record)| record.managed_enabled(id, &policy, &markets) == Some(true));
            if !enabled {
                continue;
            }
            let Ok(Some(document)) = marketplace_document(&root, registration, store.rules) else {
                continue;
            };
            let Ok(entry) = marketplace_entry(&document.manifest, name) else {
                continue;
            };
            if !command::is_command_source_entry(entry) {
                continue;
            }
            let spec = match command::CommandSourceSpec::parse(&entry["source"]) {
                Ok(spec) => spec,
                Err(error) => {
                    report.errors.push(format!("{id}: {error}"));
                    continue;
                }
            };
            let matching: Vec<_> = applicable
                .into_iter()
                .filter(|(_, record)| {
                    record
                        .command_source
                        .as_ref()
                        .is_some_and(|accepted| accepted.matches_spec(&spec))
                        && (!missing_only || !record.install_path.is_dir())
                })
                .collect();
            if matching.is_empty() {
                continue;
            }
            let outcome = async {
                let source = store
                    .install_source_from_entry(registration, market, &document, entry)
                    .map_err(|error| error.message)?
                    .ok_or("Unsupported plugin source in the registered marketplace")?;
                let release = store.prepare_release(&root, id, source).await?;
                let prior: Vec<_> = matching
                    .iter()
                    .filter(|(_, record)| {
                        record.version != release.version || record.install_path != release.path
                    })
                    .map(|(record, _)| *record)
                    .collect();
                if !prior.is_empty() {
                    Self::save_release(&root, id, &prior, &release)?;
                    return Ok::<_, String>(true);
                }
                Ok(missing_only)
            }
            .await;
            match outcome {
                Ok(true) => report.updated.push(id.clone()),
                Ok(false) => (),
                Err(error) => report.errors.push(format!("{id}: {error}")),
            }
        }
        Ok(report)
    }
}
