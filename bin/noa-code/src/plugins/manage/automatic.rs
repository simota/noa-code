use std::io;

use serde_json::{Value, json};

use super::{
    Installation, MARKETPLACES, Scope, Store, WriteScope, git, marketplace_document,
    marketplace_entry, plugin_id, update_settings_file,
};
use crate::settings::Settings;

mod command_refresh;
mod official;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(crate) struct PluginUpdates {
    pub(crate) updated: Vec<String>,
    pub(crate) skipped: Vec<String>,
    pub(crate) errors: Vec<String>,
    pub(crate) notices: Vec<String>,
}

impl<'a> Store<'a> {
    pub(crate) fn session_auto_update(
        self,
        name: &str,
        settings: &'a Settings,
        trust_workspace: bool,
    ) -> Result<Option<bool>, String> {
        let store = self.with_managed(&settings.managed_plugins);
        if !settings.plugin_auto_updates_enabled()
            || store.check_marketplace_is_writable(name).is_err()
        {
            return Ok(None);
        }
        let markets = store.catalog()?;
        let registration = markets
            .get(name)
            .ok_or("Marketplace is no longer registered")?;
        Ok(Some(marketplace_auto_updates(
            name,
            registration,
            settings,
            trust_workspace,
        )))
    }

    pub(crate) fn set_session_auto_update(
        self,
        name: &str,
        enabled: bool,
        settings: &'a Settings,
        trust_workspace: bool,
    ) -> Result<(), String> {
        let store = self.with_managed(&settings.managed_plugins);
        let _mutation = store.lock_mutations()?;
        store
            .check_marketplace_is_writable(name)
            .map_err(|error| error.message)?;
        let markets = store.catalog()?;
        let previous = markets
            .get(name)
            .ok_or("Marketplace is no longer registered")?;
        let root = store.registry_root()?;
        store.check_marketplace_registry(&root)?;
        let mut declaration = None;
        for scope in WriteScope::ORDER {
            if !scope.selected_by(store.sources) || scope == WriteScope::Project && !trust_workspace
            {
                continue;
            }
            if let Some(entry) = store.read_scope(scope)?["extraKnownMarketplaces"].get(name)
                && entry.is_object()
            {
                declaration = Some((scope, entry.clone()));
                break;
            }
        }
        let mut updated = previous.clone();
        updated["autoUpdate"] = json!(enabled);
        let replace = |prior: &Value, next: &Value| {
            update_settings_file(&root, MARKETPLACES, |entries| {
                let entry = entries
                    .get_mut(name)
                    .filter(|entry| *entry == prior)
                    .ok_or_else(|| {
                        io::Error::other("Marketplace registration changed during update")
                    })?;
                *entry = next.clone();
                Ok(())
            })
            .map_err(|error| format!("Cannot save marketplace auto-update: {error}"))
        };
        replace(previous, &updated)?;
        if let Some((scope, declaration)) = declaration
            && let Err(mut error) =
                store.change_setting(scope, "extraKnownMarketplaces", |entries| {
                    let entry = entries
                        .get_mut(name)
                        .filter(|entry| **entry == declaration)
                        .ok_or_else(|| {
                            io::Error::other("Marketplace declaration changed during update")
                        })?;
                    entry["autoUpdate"] = json!(enabled);
                    Ok(())
                })
        {
            if let Err(restore) = replace(&updated, previous) {
                error.push_str(&format!(
                    ". Cannot restore marketplace auto-update: {restore}"
                ));
            }
            return Err(error);
        }
        Ok(())
    }

    pub(crate) async fn auto_update_plugins(
        self,
        settings: &'a Settings,
        trust_workspace: bool,
    ) -> Result<PluginUpdates, String> {
        let mut report = PluginUpdates::default();
        if !settings.plugin_auto_updates_enabled() {
            return Ok(report);
        }
        let store = self.with_managed(&settings.managed_plugins);
        for (name, registration) in store.catalog()? {
            if !marketplace_auto_updates(&name, &registration, settings, trust_workspace)
                || has_headers_helper(&registration)
            {
                continue;
            }
            if let Err(error) = store
                .update_marketplace_plugins(&name, settings, trust_workspace, true, &mut report)
                .await
            {
                report.errors.push(format!("Marketplace {name}: {error}"));
            }
        }
        Ok(report)
    }

    pub(crate) async fn update_marketplace_from_panel(
        self,
        name: &str,
        settings: &'a Settings,
        trust_workspace: bool,
    ) -> Result<PluginUpdates, String> {
        let mut report = PluginUpdates::default();
        self.with_managed(&settings.managed_plugins)
            .update_marketplace_plugins(name, settings, trust_workspace, false, &mut report)
            .await?;
        Ok(report)
    }

    async fn update_marketplace_plugins(
        self,
        market: &str,
        settings: &Settings,
        trust_workspace: bool,
        automatic: bool,
        report: &mut PluginUpdates,
    ) -> Result<(), String> {
        let _mutation = self.lock_mutations()?;
        let markets = self.catalog()?;
        let registration = markets
            .get(market)
            .ok_or("Marketplace is no longer registered")?;
        if automatic
            && (!marketplace_auto_updates(market, registration, settings, trust_workspace)
                || has_headers_helper(registration))
        {
            return Ok(());
        }
        self.check_registered_marketplace(market, Some(registration))
            .map_err(|error| error.message)?;
        let root = self.registry_root()?;
        let mut needs_refresh = true;
        if automatic
            && matches!(
                registration["source"]["source"].as_str(),
                Some("github" | "git")
            )
            && let Ok(Some(document)) = marketplace_document(&root, registration, self.rules)
            && let Some(checkout) = document.checkout
        {
            match git::marketplace_matches(&root, &checkout, &registration["source"]).await {
                Ok(was_current) => needs_refresh = !was_current,
                Err(error)
                    if settings
                        .model_environment("CLAUDE_CODE_PLUGIN_KEEP_MARKETPLACE_ON_FAILURE")
                        .as_deref()
                        == Some("1") =>
                {
                    return Err(error);
                }
                Err(_) => (),
            }
        }
        let markets = if needs_refresh {
            self.update_marketplace(market, registration).await?;
            self.catalog()?
        } else {
            markets
        };
        let registration = markets
            .get(market)
            .ok_or("Marketplace is no longer registered")?;
        let Some(document) = marketplace_document(&root, registration, self.rules)? else {
            return Ok(());
        };
        let mut migrated = self
            .migrate_marketplace_renames(
                market,
                registration,
                &document,
                settings,
                trust_workspace,
                true,
            )
            .await;
        report.notices.append(&mut migrated.notices);
        report.errors.append(&mut migrated.errors);
        if !automatic {
            report.skipped.extend(migrated.skipped);
        }
        let policy = self.marketplace_policy()?;
        for (id, records) in self.installations()? {
            let Some((name, origin)) = plugin_id(&id) else {
                continue;
            };
            if origin != market
                || policy.plugin_state(&id) == Some(false)
                || migrated.handled.contains(&id)
            {
                continue;
            }
            let applicable: Vec<_> = records
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|record| Some((record, Installation::parse(record)?)))
                .filter(|(_, record)| {
                    record.applies(self.cwd, self.sources)
                        && (record.scope != Scope::Managed
                            || record
                                .managed_enabled(&id, &policy, &markets)
                                .unwrap_or_else(|| policy.plugin_state(&id) == Some(true)))
                })
                .collect();
            if applicable.is_empty() {
                continue;
            }
            let outcome = async {
                let entry = marketplace_entry(&document.manifest, name)?;
                if needs_individual_update(entry) {
                    if !automatic && !report.skipped.contains(&id) {
                        report.skipped.push(id.clone());
                    }
                    return Ok(false);
                }
                let release = if let Some(release) = migrated.releases.remove(&id) {
                    release
                } else {
                    let source = self
                        .install_source_from_entry(registration, market, &document, entry)
                        .map_err(|error| error.message)?
                        .ok_or("Unsupported plugin source in the registered marketplace")?;
                    self.prepare_release(&root, &id, source).await?
                };
                let prior: Vec<_> = applicable
                    .iter()
                    .filter(|(_, record)| {
                        record.version != release.version || record.install_path != release.path
                    })
                    .map(|(record, _)| *record)
                    .collect();
                if prior.is_empty() {
                    return Ok(false);
                }
                Self::save_release(&root, &id, &prior, &release)?;
                Ok::<_, String>(true)
            }
            .await;
            match outcome {
                Ok(true) => report.updated.push(id),
                Ok(false) => (),
                Err(error) => report.errors.push(format!("{id}: {error}")),
            }
        }
        let replacements: std::collections::BTreeSet<_> = policy
            .renamed_plugins()
            .values()
            .flatten()
            .map(String::as_str)
            .filter(|id| {
                policy.plugin_state(id) == Some(true)
                    && plugin_id(id).is_some_and(|(_, origin)| origin == market)
            })
            .collect();
        let store = self.with_managed(&policy);
        for id in replacements {
            match store
                .provision_managed_plugin(&markets, &policy, id, false)
                .await
            {
                Ok((changed, resolution)) => {
                    if changed && !report.updated.iter().any(|updated| updated == id) {
                        report.updated.push(id.to_owned());
                    }
                    report.errors.extend(
                        resolution
                            .into_parts()
                            .1
                            .into_iter()
                            .map(|warning| format!("{id}: {warning}")),
                    );
                }
                Err(error) => report.errors.push(format!("{id}: {error}")),
            }
        }
        Ok(())
    }
}

fn has_headers_helper(object: &Value) -> bool {
    !object["headersHelper"].is_null() || !object["source"]["headersHelper"].is_null()
}

pub(super) fn needs_individual_update(entry: &Value) -> bool {
    has_headers_helper(entry) || entry["source"]["source"] == "command"
}

pub(super) fn marketplace_auto_updates(
    name: &str,
    registration: &Value,
    settings: &Settings,
    trust_workspace: bool,
) -> bool {
    if registration[crate::plugins::SEED_DIR_FIELD].is_string() {
        return false;
    }
    settings
        .marketplace_auto_update(name, trust_workspace)
        .or_else(|| registration["autoUpdate"].as_bool())
        .unwrap_or_else(|| {
            matches!(
                name,
                "claude-plugins-official"
                    | "claude-code-marketplace"
                    | "claude-code-plugins"
                    | "anthropic-marketplace"
                    | "anthropic-plugins"
                    | "agent-skills"
                    | "anthropic-agent-skills"
                    | "life-sciences"
                    | "claude-for-legal"
                    | "claude-for-financial-services"
                    | "financial-services-plugins"
            ) && git::github_source(&registration["source"])
                .is_some_and(|repo| repo.starts_with("anthropics/"))
        })
}
