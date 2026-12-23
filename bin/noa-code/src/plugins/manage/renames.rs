use std::collections::{BTreeMap, BTreeSet};
use std::io;

use serde_json::{Value, json};

use super::{
    INSTALLED, InstallLocation, Installation, MarketplaceDocument, Release, Store, WriteScope,
    entry_object, marketplace_document, marketplace_entry, plugin_id, refresh, remove,
    update_settings_file, utf8_path,
};
use crate::plugins::renames;
use crate::settings::{Settings, managed::PluginPolicy};
use crate::tui;

#[derive(Default)]
pub(crate) struct RenameReport {
    pub changed: bool,
    pub notices: Vec<String>,
    pub removed: Vec<String>,
    pub(super) errors: Vec<String>,
    pub(super) skipped: BTreeSet<String>,
    pub(super) handled: BTreeSet<String>,
    pub(super) releases: BTreeMap<String, Release>,
}

impl RenameReport {
    pub(crate) fn print(&self) {
        for notice in self.notices.iter().chain(&self.errors) {
            eprintln!("{}", tui::safe_text(notice));
        }
    }
}

struct SettingChange {
    key: &'static str,
    old: Value,
    target: Option<Value>,
}

enum Migration {
    Unchanged,
    Applied(Option<Release>),
    NeedsIndividualUpdate,
}

impl Store<'_> {
    pub(in crate::plugins) fn resolve_managed_renames(
        self,
        policy: &PluginPolicy,
    ) -> Result<Option<PluginPolicy>, String> {
        if !policy.renamed_plugins().is_empty()
            || super::registry_root(self.config).is_none()
            || !policy
                .plugin_states()
                .any(|(id, _)| plugin_id(id).is_some())
        {
            return Ok(None);
        }
        let root = match self.registry_root()?.canonicalize() {
            Ok(root) if root.is_dir() => root,
            Ok(_) => return Ok(None),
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
        let markets = super::effective_marketplaces(&root, self.rules, policy)?;
        let mut documents = BTreeMap::new();
        let mut aliases = BTreeMap::new();
        for (id, _) in policy.plugin_states() {
            let Some((name, market)) = plugin_id(id) else {
                continue;
            };
            let Some(registration) = markets.get(market) else {
                continue;
            };
            if policy
                .check_marketplace(market, Some(registration))
                .is_err()
            {
                continue;
            }
            let Some(document) = documents
                .entry(market)
                .or_insert_with(|| {
                    marketplace_document(&root, registration, self.rules)
                        .ok()
                        .flatten()
                })
                .as_ref()
            else {
                continue;
            };
            let (Some(mapping), Some(plugins)) = (
                document.manifest["renames"].as_object(),
                document.manifest["plugins"].as_array(),
            ) else {
                continue;
            };
            let Ok(target) = renames::resolve(mapping, plugins, name) else {
                continue;
            };
            let target = target.map(|name| format!("{name}@{market}"));
            if target.as_deref().is_some_and(|id| plugin_id(id).is_none()) {
                continue;
            }
            aliases.insert(id.to_owned(), target);
        }
        Ok((!aliases.is_empty()).then(|| policy.with_plugin_renames(aliases)))
    }

    pub(crate) async fn migrate_renames(
        self,
        settings: &Settings,
        trust_workspace: bool,
    ) -> RenameReport {
        self.reconcile_marketplaces(settings, trust_workspace, false)
            .await
    }

    pub(crate) async fn reconcile_startup_marketplaces(
        self,
        settings: &Settings,
        trust_workspace: bool,
    ) -> RenameReport {
        self.reconcile_marketplaces(settings, trust_workspace, true)
            .await
    }

    async fn reconcile_marketplaces(
        self,
        settings: &Settings,
        trust_workspace: bool,
        startup: bool,
    ) -> RenameReport {
        let mut report = RenameReport::default();
        if self.config.is_some()
            && !settings.safe_mode()
            && let Err(error) = self
                .reconcile_registered_marketplaces(settings, trust_workspace, startup, &mut report)
                .await
        {
            report
                .errors
                .push(format!("Cannot migrate plugins: {error}"));
        }
        report
    }

    async fn reconcile_registered_marketplaces(
        self,
        settings: &Settings,
        trust_workspace: bool,
        startup: bool,
        report: &mut RenameReport,
    ) -> Result<(), String> {
        let root = match self.registry_root()?.canonicalize() {
            Ok(root) if root.is_dir() => root,
            Ok(_) => return Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(());
            }
            Err(error) => return Err(format!("Cannot open the plugin registry: {error}")),
        };
        let markets = self.catalog()?;
        if markets.is_empty() {
            return Ok(());
        }
        let mut lock = None;
        let mut local_readable = None;
        for (market, registration) in &markets {
            if self
                .check_registered_marketplace(market, Some(registration))
                .is_err()
            {
                continue;
            }
            let Ok(Some(document)) = marketplace_document(&root, registration, self.rules) else {
                continue;
            };
            if document.manifest["renames"]
                .as_object()
                .is_none_or(|mapping| mapping.is_empty())
                && !(startup && document.manifest["forceRemoveDeletedPlugins"] == true)
            {
                continue;
            }
            if lock.is_none() {
                lock = Some(self.lock_mutations()?);
            }
            let current = self.catalog()?;
            let Some(registration) = current.get(market) else {
                continue;
            };
            if self
                .check_registered_marketplace(market, Some(registration))
                .is_err()
            {
                continue;
            }
            let Some(document) = marketplace_document(&root, registration, self.rules)? else {
                continue;
            };
            if startup
                && document.manifest["forceRemoveDeletedPlugins"] == true
                && let Err(error) = self.force_remove_deleted_plugins(
                    market,
                    registration,
                    &document.manifest,
                    report,
                )
            {
                report.errors.push(format!(
                    "Marketplace {market:?}: Cannot automatically uninstall removed plugins: {error}"
                ));
            }
            if startup
                && self.sources.local
                && !*local_readable
                    .get_or_insert_with(|| self.read_scope(WriteScope::Local).is_ok())
            {
                continue;
            }
            let migrated = self
                .migrate_marketplace_renames(
                    market,
                    registration,
                    &document,
                    settings,
                    trust_workspace,
                    !refresh::install_refresh_disabled(settings),
                )
                .await;
            report.changed |= migrated.changed;
            report.notices.extend(migrated.notices);
            report.errors.extend(migrated.errors);
            for id in migrated.skipped {
                report.notices.push(format!("Update {id} individually."));
            }
        }
        Ok(())
    }

    pub(super) async fn migrate_marketplace_renames(
        self,
        market: &str,
        registration: &Value,
        document: &MarketplaceDocument,
        settings: &Settings,
        trust_workspace: bool,
        allow_download: bool,
    ) -> RenameReport {
        let mut report = RenameReport::default();
        if self.config.is_none() || settings.safe_mode() {
            return report;
        }
        let (Some(mapping), Some(plugins)) = (
            document.manifest["renames"].as_object(),
            document.manifest["plugins"].as_array(),
        ) else {
            return report;
        };
        if mapping.is_empty() {
            return report;
        }
        let policy = match self.marketplace_policy() {
            Ok(policy) => policy,
            Err(error) => {
                report.errors.push(error);
                return report;
            }
        };
        for old in mapping.keys() {
            let old_id = format!("{old}@{market}");
            if plugin_id(&old_id).is_none() || policy.plugin_state(&old_id).is_some() {
                continue;
            }
            let Ok(target) = renames::resolve(mapping, plugins, old) else {
                continue;
            };
            let target_id = target.map(|target| format!("{target}@{market}"));
            if target_id
                .as_ref()
                .is_some_and(|id| plugin_id(id).is_none() || policy.plugin_state(id).is_some())
            {
                continue;
            }
            report.handled.insert(old_id.clone());
            let result = self
                .migrate_rename(
                    registration,
                    document,
                    &old_id,
                    target_id.as_deref(),
                    (trust_workspace, allow_download),
                    target_id.as_deref().and_then(|id| report.releases.get(id)),
                )
                .await;
            match result {
                Ok(Migration::Applied(release)) => {
                    report.changed = true;
                    let message = match target {
                        Some(target) => {
                            format!("Renamed to {target:?} in the {market:?} marketplace")
                        }
                        None => format!("Removed from the {market:?} marketplace"),
                    };
                    report.notices.push(format!("{old_id}: {message}"));
                    if let (Some(id), Some(release)) = (target_id, release) {
                        report.releases.insert(id, release);
                    }
                }
                Ok(Migration::Unchanged) => (),
                Ok(Migration::NeedsIndividualUpdate) => {
                    if let Some(id) = target_id {
                        report.skipped.insert(id);
                    }
                }
                Err(error) => report
                    .errors
                    .push(format!("{old_id}: Cannot migrate plugin: {error}")),
            }
        }
        report
    }

    async fn migrate_rename(
        self,
        registration: &Value,
        document: &MarketplaceDocument,
        old: &str,
        new: Option<&str>,
        (trust_workspace, allow_download): (bool, bool),
        cached_release: Option<&Release>,
    ) -> Result<Migration, String> {
        let installed = self.installations()?;
        let old_rows = installed
            .get(old)
            .map(|rows| {
                rows.as_array()
                    .ok_or("Expected a list of installation records")
            })
            .transpose()?
            .map_or(&[][..], Vec::as_slice);
        let applicable = |row: &&Value| {
            Installation::parse(row).is_some_and(|record| {
                record.applies(self.cwd, self.sources)
                    && WriteScope::from_record(record.scope)
                        .is_some_and(|scope| scope.selected_by(self.sources))
            })
        };
        let rows: Vec<_> = old_rows.iter().filter(applicable).collect();
        let project_writable = trust_workspace || rows.iter().any(|row| row["scope"] == "project");
        let mut edits = Vec::new();
        for scope in WriteScope::ORDER {
            if !scope.selected_by(self.sources) || scope == WriteScope::Project && !project_writable
            {
                continue;
            }
            let scope_settings = self.read_scope(scope)?;
            let changes: Vec<_> = ["enabledPlugins", "pluginConfigs"]
                .into_iter()
                .filter_map(|key| {
                    Some(SettingChange {
                        key,
                        old: scope_settings[key].get(old)?.clone(),
                        target: new.and_then(|id| scope_settings[key].get(id)).cloned(),
                    })
                })
                .collect();
            if !changes.is_empty() {
                edits.push((scope, changes));
            }
        }
        if edits.is_empty() && (new.is_none() || rows.is_empty()) {
            return Ok(Migration::Unchanged);
        }
        let target = new
            .map(|id| {
                let (name, market) = plugin_id(id).ok_or("Invalid replacement plugin ID")?;
                let entry = marketplace_entry(&document.manifest, name)?;
                Ok::<_, String>((id, market, entry))
            })
            .transpose()?;
        if target.is_some_and(|(_, _, entry)| super::automatic::needs_individual_update(entry)) {
            return Ok(Migration::NeedsIndividualUpdate);
        }
        let mut prepared = None;
        let registry_change = match target {
            Some((new, market, entry)) if !rows.is_empty() => {
                let existing = installed
                    .get(new)
                    .map(|rows| {
                        rows.as_array()
                            .ok_or("Expected a list of replacement installation records")
                    })
                    .transpose()?
                    .map_or(&[][..], Vec::as_slice);
                let mut replacement = existing.to_vec();
                let additions: Vec<_> = rows
                    .iter()
                    .filter(|row| {
                        !existing.iter().any(|present| {
                            present["scope"] == row["scope"]
                                && present["projectPath"] == row["projectPath"]
                        })
                    })
                    .collect();
                if !additions.is_empty() {
                    let release = if let Some(release) = cached_release {
                        release
                    } else {
                        let source = self
                            .install_source_from_entry(registration, market, document, entry)
                            .map_err(|error| error.message)?
                            .ok_or("Unsupported replacement plugin source")?;
                        if !allow_download && matches!(source.location, InstallLocation::Remote(_))
                        {
                            return Err("Replacement plugin download is disabled".into());
                        }
                        prepared = Some(
                            self.prepare_release(&self.registry_root()?, new, source)
                                .await?,
                        );
                        prepared.as_ref().expect("release was prepared")
                    };
                    let path = utf8_path(&release.path)?;
                    for row in additions {
                        let mut row = (*row).clone();
                        row["installPath"] = json!(path);
                        row["version"] = json!(release.version);
                        replacement.push(row);
                    }
                }
                let remaining: Vec<_> = old_rows
                    .iter()
                    .filter(|row| !applicable(row))
                    .cloned()
                    .collect();
                Some((new, remaining, replacement))
            }
            _ => None,
        };
        let mut applied = 0;
        let result: Result<(), String> = (|| {
            for (scope, changes) in &edits {
                self.edit_rename_settings(*scope, old, new, changes, false)?;
                applied += 1;
            }
            if let Some((new, remaining, replacement)) = registry_change {
                update_settings_file(&self.registry_root()?, INSTALLED, |registry| {
                    let plugins = remove::plugin_records(registry)?;
                    if plugins.get(old) != installed.get(old)
                        || plugins.get(new) != installed.get(new)
                    {
                        return Err(io::Error::other(
                            "Plugin registration changed during rename",
                        ));
                    }
                    if remaining.is_empty() {
                        plugins.remove(old);
                    } else {
                        plugins.insert(old.into(), json!(remaining));
                    }
                    plugins.insert(new.into(), json!(replacement));
                    Ok(())
                })
                .map_err(|error| error.to_string())?;
            }
            Ok(())
        })();
        if let Err(mut error) = result {
            for (scope, changes) in edits[..applied].iter().rev() {
                if let Err(restore) = self.edit_rename_settings(*scope, old, new, changes, true) {
                    error.push_str(&format!(
                        ". Cannot restore {} settings: {restore}",
                        scope.record_scope().label()
                    ));
                }
            }
            return Err(error);
        }
        Ok(Migration::Applied(prepared))
    }

    fn edit_rename_settings(
        self,
        scope: WriteScope,
        old: &str,
        new: Option<&str>,
        changes: &[SettingChange],
        restore: bool,
    ) -> Result<(), String> {
        self.change_scope(scope, |settings| {
            for change in changes {
                let entries = entry_object(settings, change.key)?;
                let existing_target = new.and_then(|id| entries.get(id));
                let expected_old = (!restore).then_some(&change.old);
                let expected_target = change
                    .target
                    .as_ref()
                    .or_else(|| (restore && new.is_some()).then_some(&change.old));
                if entries.get(old) != expected_old || existing_target != expected_target {
                    return Err(io::Error::other("Plugin settings changed during rename"));
                }
                if restore {
                    entries.insert(old.into(), change.old.clone());
                    if let Some(id) = new.filter(|_| change.target.is_none()) {
                        entries.remove(id);
                    }
                } else {
                    entries.remove(old);
                    if let Some(id) = new {
                        entries.entry(id).or_insert_with(|| change.old.clone());
                    }
                }
            }
            Ok(())
        })
    }
}
