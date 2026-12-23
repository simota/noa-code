use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::{
    INSTALLED, Installation, MARKETPLACES, Scope, Store, WriteScope, entry_object, hosted,
    marketplace_name, plugin_id, renames::RenameReport, report, update_settings_file,
};
use crate::plugins::renames;
use crate::settings::managed::PluginPolicy;

const SCOPES: [WriteScope; 3] = [WriteScope::User, WriteScope::Project, WriteScope::Local];

struct Failure {
    message: String,
    code: &'static str,
}

struct MarketplaceScope {
    scope: WriteScope,
    declaration: Option<Value>,
    enabled: Map<String, Value>,
}

impl Failure {
    fn new(message: impl Into<String>, code: &'static str) -> Self {
        Self {
            message: message.into(),
            code,
        }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::new(message, "error_unknown")
    }
}

#[derive(Default)]
pub(super) struct Cleanup {
    kept_data: bool,
    registry_unreadable: bool,
    pub(super) notices: Vec<String>,
}

impl Store<'_> {
    pub(in crate::plugins) fn uninstall(
        self,
        plugin: &str,
        scope: WriteScope,
        keep_data: bool,
        as_json: bool,
    ) -> Result<(), String> {
        self.uninstall_reviewed(plugin, scope, keep_data, as_json, false)
    }

    pub(super) fn uninstall_reviewed(
        self,
        plugin: &str,
        scope: WriteScope,
        keep_data: bool,
        as_json: bool,
        project_enabled: bool,
    ) -> Result<(), String> {
        let label = scope.record_scope().label();
        let mut fields = json!({"plugin":plugin,"scope":label});
        let message = match self.remove_installation(plugin, scope, keep_data, project_enabled) {
            Ok((id, cleanup)) => {
                fields["pluginId"] = json!(id);
                fields["keptData"] = json!(cleanup.kept_data);
                if cleanup.registry_unreadable {
                    fields["savedKept"] = json!("install_records_unreadable");
                }
                let name = plugin_id(&id).expect("installed plugin ID").0;
                let mut message =
                    format!("Successfully uninstalled plugin: {name} (scope: {label})");
                if let Some(notice) = self.orphan_notice(scope) {
                    message.push('\n');
                    message.push_str(&notice);
                }
                append_notices(&mut message, cleanup.notices);
                Ok(message)
            }
            Err(error) => {
                fields["failureCode"] = json!(error.code);
                Err(error.message)
            }
        };
        report("uninstall", as_json, &message, fields)
    }

    fn remove_installation(
        self,
        plugin: &str,
        scope: WriteScope,
        keep_data: bool,
        project_enabled: bool,
    ) -> Result<(String, Cleanup), Failure> {
        let installed = self.installations()?;
        let (id, record, _) = self.find_installation(&installed, plugin, Some(scope)).map_err(|error| {
            if error.starts_with("Plugin is in more than one") {
                Failure::new(error, "ambiguous_plugin")
            } else {
                let label = scope.record_scope().label();
                Failure::new(
                    format!("Plugin \"{plugin}\" is not installed in {label} scope. Use --scope to specify the correct scope."),
                    "not_installed_at_scope",
                )
            }
        })?;
        if plugin_id(id).is_none() {
            return Err(Failure::new(
                "Expected a marketplace plugin ID",
                "invalid_plugin",
            ));
        }
        if self.marketplace_policy()?.plugin_state(id) == Some(true) {
            return Err(Failure::new(
                format!("Plugin {id:?} is required by managed settings"),
                "managed_plugin",
            ));
        }
        let cleanup = self.uninstall_record(id, record, scope, keep_data, project_enabled)?;
        Ok((id.to_owned(), cleanup))
    }

    fn uninstall_record(
        self,
        id: &str,
        record: &Value,
        scope: WriteScope,
        keep_data: bool,
        project_enabled: bool,
    ) -> Result<Cleanup, Failure> {
        let root = self.registry_root()?;
        let mut previous = None;
        self.change_scope(scope, |settings| {
            let enabled = optional_map(settings, "enabledPlugins")?;
            if project_enabled
                && enabled.as_ref().and_then(|entries| entries.get(id)) != Some(&Value::Bool(true))
            {
                return Err(io::Error::other(
                    "The project plugin setting changed. Open the uninstall menu again.",
                ));
            }
            if let Some(enabled) = enabled {
                previous = enabled.remove(id);
            }
            Ok(())
        })
        .map_err(|error| Failure::new(error, "settings_still_on"))?;
        let removed = update_settings_file(&root, INSTALLED, |registry| {
            let plugins = plugin_records(registry)?;
            let records = plugins
                .get_mut(id)
                .and_then(Value::as_array_mut)
                .ok_or_else(install_changed)?;
            let index = records
                .iter()
                .position(|entry| entry == record)
                .ok_or_else(install_changed)?;
            records.remove(index);
            if records.is_empty() {
                plugins.remove(id);
            }
            Ok(())
        });
        if let Err(error) = removed {
            let message = format!("Cannot remove the installed plugin record: {error}");
            if let Some(previous) = previous
                && let Err(rollback) = self.change_setting(scope, "enabledPlugins", |enabled| {
                    match enabled.get(id) {
                        None => {
                            enabled.insert(id.to_owned(), previous);
                        }
                        Some(current) if *current == previous => {}
                        Some(_) => {
                            return Err(io::Error::other(
                                "Plugin setting changed during uninstall",
                            ));
                        }
                    }
                    Ok(())
                })
            {
                return Err(format!("{message}. Cannot restore plugin setting: {rollback}").into());
            }
            return Err(message.into());
        }
        Ok(self.cleanup_plugin(&root, id, keep_data))
    }

    pub(super) fn force_remove_deleted_plugins(
        self,
        market: &str,
        registration: &Value,
        manifest: &Value,
        report: &mut RenameReport,
    ) -> Result<(), String> {
        if marketplace_name(manifest)? != market {
            return Err("Marketplace manifest name differs from the registration".into());
        }
        let entries = manifest["plugins"]
            .as_array()
            .expect("validated marketplace");
        let names = entries
            .iter()
            .map(|entry| {
                entry["name"]
                    .as_str()
                    .filter(|name| !name.trim().is_empty())
                    .ok_or("Marketplace plugin entry needs a name")
            })
            .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
        let aliases = manifest
            .get("renames")
            .map(|value| {
                value
                    .as_object()
                    .ok_or("Marketplace renames must be an object")
            })
            .transpose()?;
        if registration.get("managedName").is_some()
            && self
                .read(MARKETPLACES)?
                .as_ref()
                .and_then(|personal| personal.get(market))
                .is_some_and(|personal| personal["source"] != registration["source"])
        {
            return Err(
                "Managed and personal marketplaces have different sources for this name".into(),
            );
        }
        for (id, records) in self.installations()? {
            let Some((name, origin)) = plugin_id(&id) else {
                continue;
            };
            if origin != market || names.contains(name) {
                continue;
            }
            if let Some(aliases) = aliases.filter(|aliases| aliases.contains_key(name))
                && renames::resolve(aliases, entries, name) != Ok(None)
            {
                continue;
            }
            let mut removed = false;
            for record in records.as_array().into_iter().flatten() {
                let Some(scope) = Installation::parse(record)
                    .filter(|install| install.applies(self.cwd, self.sources))
                    .and_then(|install| WriteScope::from_record(install.scope))
                    .filter(|scope| scope.selected_by(self.sources))
                else {
                    continue;
                };
                match self.uninstall_record(&id, record, scope, false, false) {
                    Ok(cleanup) => {
                        removed = true;
                        report.notices.extend(cleanup.notices);
                    }
                    Err(error) => report.errors.push(format!(
                        "{id}: Cannot automatically uninstall from {} scope: {}",
                        scope.record_scope().label(),
                        error.message
                    )),
                }
            }
            if removed {
                report.changed = true;
                report.notices.push(format!(
                    "{id}: Uninstalled after removal from the {market:?} marketplace"
                ));
                report.removed.push(id);
            }
        }
        Ok(())
    }

    pub(super) fn remove_marketplace(
        self,
        name: &str,
        requested: Option<WriteScope>,
        as_json: bool,
    ) -> Result<(), String> {
        let mut fields = json!({"marketplace":name});
        let result = self
            .remove_marketplace_registration(name, requested)
            .map_err(|error| {
                fields["failureCode"] = json!(error.code);
                error.message
            });
        report("marketplace-remove", as_json, &result, fields)
    }

    fn remove_marketplace_registration(
        self,
        name: &str,
        requested: Option<WriteScope>,
    ) -> Result<String, Failure> {
        if plugin_id(&format!("entry@{name}")).is_none() || name == "anthropic-plugin-directory" {
            return Err(Failure::new(
                "Invalid or reserved marketplace name",
                "invalid_source",
            ));
        }
        if requested.is_none() {
            self.check_marketplace_is_writable(name).map_err(|error| {
                Failure::new(error.message, error.code.unwrap_or("managed_policy"))
            })?;
        } else if self
            .marketplace_policy()?
            .declared_marketplaces()
            .contains_key(name)
        {
            return Err(Failure::new(
                format!("Marketplace {name:?} is declared by managed settings"),
                "managed_policy",
            ));
        }
        let markets = self.catalog()?;
        let registration = markets.get(name);
        let settings: Vec<_> = SCOPES
            .into_iter()
            .map(|scope| self.read_scope(scope).map(|settings| (scope, settings)))
            .collect::<Result<_, _>>()?;
        let declared = |settings: &Value| settings["extraKnownMarketplaces"].get(name).is_some();
        if let Some(scope) = requested
            && !settings
                .iter()
                .any(|(target, settings)| *target == scope && declared(settings))
        {
            let label = scope.record_scope().label();
            return Err(Failure::new(
                format!(
                    "Marketplace '{name}' is not declared in {label} settings. Omit --scope to remove it from all scopes."
                ),
                "not_declared_at_scope",
            ));
        }
        if registration.is_none() && !settings.iter().any(|(_, settings)| declared(settings)) {
            return Err(Failure::new(
                format!("Marketplace '{name}' not found"),
                "not_configured",
            ));
        }
        let last = !settings.iter().any(|(target, settings)| {
            requested.is_some_and(|scope| scope != *target) && declared(settings)
        });
        let from_market = |id: &str| plugin_id(id).is_some_and(|(_, market)| market == name);
        let message = if let Some(scope) = requested {
            format!(
                "Successfully removed marketplace: {name} (from {} settings)",
                scope.record_scope().label()
            )
        } else {
            format!("Successfully removed marketplace: {name}")
        };
        if !last {
            let scope = requested.expect("marketplace removal from one scope");
            self.change_setting(scope, "extraKnownMarketplaces", |markets| {
                markets.remove(name);
                Ok(())
            })?;
            return Ok(message);
        }
        let root = self.registry_root()?;
        let installed = self.installations()?;
        let policy = self.marketplace_policy()?;
        if let Some((id, _)) = policy
            .plugin_states()
            .find(|(id, enabled)| *enabled && from_market(id))
        {
            return Err(Failure::new(
                format!("Marketplace {name:?} contains plugin {id:?} required by managed settings"),
                "managed_plugin",
            ));
        }
        check_managed(&installed, &markets, &policy, from_market)
            .map_err(|error| Failure::new(error.to_string(), "managed_plugin"))?;
        let scopes: Vec<_> = settings
            .iter()
            .filter_map(|(scope, settings)| {
                let declaration = settings["extraKnownMarketplaces"].get(name).cloned();
                let enabled: Map<_, _> = settings["enabledPlugins"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(id, _)| from_market(id))
                    .map(|(id, value)| (id.clone(), value.clone()))
                    .collect();
                (declaration.is_some() || !enabled.is_empty()).then_some(MarketplaceScope {
                    scope: *scope,
                    declaration,
                    enabled,
                })
            })
            .collect();
        let removed: Map<_, _> = installed
            .into_iter()
            .filter(|(id, _)| from_market(id))
            .collect();
        let mut updated_scopes = 0;
        let mut removed_installations = false;
        let saved = (|| {
            for scope in &scopes {
                self.edit_marketplace_scope(name, scope, false)?;
                updated_scopes += 1;
            }
            if !removed.is_empty() {
                edit_marketplace_installations(&root, name, &removed, false)
                    .map_err(|error| format!("Cannot remove marketplace installations: {error}"))?;
                removed_installations = true;
            }
            if let Some(registration) = registration {
                update_settings_file(&root, MARKETPLACES, |markets| {
                    edit_entries(markets, std::iter::once((name, registration)), false)
                })
                .map_err(|error| format!("Cannot remove the marketplace registration: {error}"))?;
            }
            Ok::<(), String>(())
        })();
        if let Err(mut message) = saved {
            if removed_installations
                && let Err(error) = edit_marketplace_installations(&root, name, &removed, true)
            {
                message.push_str(&format!(
                    ". Cannot restore marketplace installations: {error}"
                ));
            }
            for scope in scopes[..updated_scopes].iter().rev() {
                if let Err(error) = self.edit_marketplace_scope(name, scope, true) {
                    message.push_str(&format!(
                        ". Cannot restore {} settings: {error}",
                        scope.scope.record_scope().label()
                    ));
                }
            }
            return Err(message.into());
        }
        let mut message = message;
        if !removed.is_empty() {
            let suffix = if removed.len() == 1 { "" } else { "s" };
            message.push_str(&format!(
                "\nAlso uninstalled {} plugin{suffix} from this marketplace:\n  {}",
                removed.len(),
                removed
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join("\n  ")
            ));
            for id in removed.keys() {
                append_notices(&mut message, self.cleanup_plugin(&root, id, false).notices);
            }
        }
        if let Some(registration) = registration
            && let Some(notice) = purge_marketplace_cache(&root, name, registration)
        {
            append_notices(&mut message, vec![notice]);
        }
        Ok(message)
    }

    fn edit_marketplace_scope(
        self,
        name: &str,
        scope: &MarketplaceScope,
        restore: bool,
    ) -> Result<(), String> {
        self.change_scope(scope.scope, |settings| {
            if let Some(declaration) = &scope.declaration {
                edit_entries(
                    entry_object(settings, "extraKnownMarketplaces")?,
                    std::iter::once((name, declaration)),
                    restore,
                )?;
            }
            if !scope.enabled.is_empty() {
                edit_entries(
                    entry_object(settings, "enabledPlugins")?,
                    scope.enabled.iter().map(|(id, value)| (id.as_str(), value)),
                    restore,
                )?;
            }
            Ok(())
        })
    }

    pub(super) fn cleanup_plugin(self, root: &Path, id: &str, keep_data: bool) -> Cleanup {
        let mut cleanup = Cleanup {
            kept_data: keep_data,
            ..Cleanup::default()
        };
        let directory = id.replace('@', "-");
        let outcome = update_settings_file(root, INSTALLED, |registry| {
            let plugins = plugin_records(registry)?;
            if plugins.contains_key(id) {
                return Ok(None);
            }
            let shared = plugins
                .keys()
                .any(|key| key.replace('@', "-").eq_ignore_ascii_case(&directory));
            let data = if keep_data || shared {
                Ok(keep_data || root.join("data").join(&directory).is_dir())
            } else {
                remove_directory(root, &["data", &directory]).map(|()| false)
            };
            Ok(Some(data))
        });
        match outcome {
            Ok(None) => return cleanup,
            Ok(Some(Ok(kept))) => cleanup.kept_data = kept,
            Ok(Some(Err(error))) => {
                cleanup.kept_data = true;
                cleanup
                    .notices
                    .push(format!("Saved data for {id} was kept: {error}"));
            }
            Err(error) => {
                cleanup.kept_data = true;
                cleanup.registry_unreadable = true;
                cleanup.notices.push(format!(
                    "Saved options and data for {id} were kept: {error}"
                ));
                return cleanup;
            }
        }
        if let Err(error) = self.change_scope(WriteScope::User, |settings| {
            if let Some(configs) = optional_map(settings, "pluginConfigs")? {
                configs.remove(id);
            }
            Ok(())
        }) {
            cleanup
                .notices
                .push(format!("Saved options for {id} were kept: {error}"));
        }
        cleanup
    }
}

fn edit_entries<'a>(
    current: &mut Map<String, Value>,
    removed: impl IntoIterator<Item = (&'a str, &'a Value)>,
    restore: bool,
) -> io::Result<()> {
    for (key, value) in removed {
        let expected = (!restore).then_some(value);
        if current.get(key) != expected {
            return Err(io::Error::other(
                "Marketplace entries changed during removal",
            ));
        }
        if restore {
            current.insert(key.to_owned(), value.clone());
        } else {
            current.remove(key);
        }
    }
    Ok(())
}

fn edit_marketplace_installations(
    root: &Path,
    name: &str,
    records: &Map<String, Value>,
    restore: bool,
) -> io::Result<()> {
    update_settings_file(root, INSTALLED, |registry| {
        let plugins = plugin_records(registry)?;
        let present = plugins
            .keys()
            .filter(|id| plugin_id(id).is_some_and(|(_, marketplace)| marketplace == name))
            .count();
        let expected = if restore { 0 } else { records.len() };
        if present != expected {
            return Err(io::Error::other(
                "Marketplace installations changed during removal",
            ));
        }
        edit_entries(
            plugins,
            records.iter().map(|(id, record)| (id.as_str(), record)),
            restore,
        )
    })
}

fn purge_marketplace_cache(root: &Path, name: &str, registration: &Value) -> Option<String> {
    let kind = registration["source"]["source"].as_str();
    if !matches!(kind, Some("github" | "git" | "url")) {
        return None;
    }
    update_settings_file(root, MARKETPLACES, |markets| {
        if !markets.keys().any(|key| key.eq_ignore_ascii_case(name)) {
            if kind == Some("url") {
                hosted::discard(root, name)?;
            } else {
                for location in [
                    &["marketplaces", ".noa-code", name][..],
                    &["marketplaces", name][..],
                ] {
                    remove_directory(root, location)?;
                }
            }
        }
        Ok(())
    })
    .err()
    .map(|error| format!("Marketplace cache was kept: {error}"))
}

pub(super) fn optional_map<'a>(
    object: &'a mut Map<String, Value>,
    key: &str,
) -> io::Result<Option<&'a mut Map<String, Value>>> {
    object
        .get_mut(key)
        .map(|value| {
            value
                .as_object_mut()
                .ok_or_else(|| io::Error::other(format!("Expected a {key} object")))
        })
        .transpose()
}

pub(super) fn plugin_records(
    registry: &mut Map<String, Value>,
) -> io::Result<&mut Map<String, Value>> {
    if registry.get("version") != Some(&json!(2)) {
        return Err(io::Error::other(
            "Unsupported installed plugin registry version",
        ));
    }
    optional_map(registry, "plugins")?
        .ok_or_else(|| io::Error::other("Expected installed plugin records"))
}

fn check_managed(
    installed: &Map<String, Value>,
    markets: &Map<String, Value>,
    policy: &PluginPolicy,
    from_market: impl Fn(&str) -> bool,
) -> io::Result<()> {
    if installed.iter().any(|(id, records)| {
        from_market(id)
            && records.as_array().is_some_and(|records| {
                records.iter().any(|record| {
                    record["scope"].as_str() == Some(Scope::Managed.label())
                        && Installation::parse(record)
                            .and_then(|row| row.managed_enabled(id, policy, markets))
                            != Some(false)
                })
            })
    }) {
        return Err(io::Error::other(
            "Marketplace contains a managed plugin and cannot be removed",
        ));
    }
    Ok(())
}

fn install_changed() -> io::Error {
    io::Error::other("Plugin registration changed during uninstall")
}

fn remove_directory(root: &Path, components: &[&str]) -> io::Result<()> {
    let mut path: PathBuf = root.canonicalize()?;
    for part in components {
        path.push(part);
        match path.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(io::Error::other(
                    "Plugin storage path must be a directory without symlinks",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }
    }
    fs::remove_dir_all(path)
}

fn append_notices(message: &mut String, notices: Vec<String>) {
    for notice in notices {
        message.push('\n');
        message.push_str(&notice);
    }
}
