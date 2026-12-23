use std::io;
use std::path::{Path, PathBuf};

use noa_code_tools::LocalPlugin;
use serde_json::{Value, json};

use super::{
    INSTALLED, InstallLocation, InstallSource, Scope, Store, WriteScope, command, git, install,
    plugin_id, report, update_settings_file, utf8_path,
};
use crate::settings::Settings;

pub(super) struct Release {
    pub(super) path: PathBuf,
    pub(super) version: String,
    pub(super) default_enabled: bool,
    pub(super) manifest_dependencies: Option<Value>,
    pub(super) command_source: Option<command::CommandSourceRecord>,
}

pub(super) struct Update {
    pub(super) id: String,
    pub(super) scope: Scope,
    pub(super) previous: String,
    pub(super) version: String,
    pub(super) changed: bool,
    pub(super) dependencies: install::Resolution,
}

impl Update {
    pub(super) fn message(&self) -> String {
        let mut message = if self.changed {
            format!(
                "Successfully updated plugin: {} ({})",
                self.id, self.version
            )
        } else {
            format!(
                "{} is already at the latest version ({}).",
                self.id, self.version
            )
        };
        self.dependencies.append_to(&mut message);
        message
    }
}

impl<'a> Store<'a> {
    pub(super) async fn prepare_release(
        self,
        root: &Path,
        id: &str,
        source: InstallSource,
    ) -> Result<Release, String> {
        let (name, _) = plugin_id(id).ok_or("Invalid plugin ID")?;
        if !self.rules.permits_context_file(&root.join(INSTALLED)) {
            return Err("Cannot access the installed plugin registry".into());
        }
        let remote;
        let (path, checkout, remote_source) = match &source.location {
            InstallLocation::Local { path, checkout } => (path.clone(), checkout.as_deref(), None),
            InstallLocation::Remote(spec) => {
                let (fetched, path) = git::Checkout::fetch_plugin(root, spec, self.rules).await?;
                remote = fetched;
                (path, Some(remote.path.as_path()), Some((&remote, spec)))
            }
            InstallLocation::Command(spec) => {
                if self.marketplace_policy()?.command_plugin_sources_disabled() {
                    return Err(command::DISABLED_ERROR.into());
                }
                let prepared = command::run_and_cache(
                    root,
                    (&source.cache_market, name),
                    spec,
                    self.cwd,
                    self.rules,
                )
                .await?;
                let (_, default_enabled, manifest_dependencies) =
                    LocalPlugin::marketplace_release_metadata(
                        &prepared.content_path,
                        name,
                        &source.entry,
                        self.rules,
                    )
                    .map_err(|error| format!("Cannot load plugin: {error}"))?;
                return Ok(Release {
                    path: prepared.cache_path,
                    version: prepared.version,
                    default_enabled,
                    manifest_dependencies,
                    command_source: Some(command::CommandSourceRecord::from_spec(spec)),
                });
            }
        };
        let read_metadata = |path: &Path| {
            LocalPlugin::marketplace_release_metadata(path, name, &source.entry, self.rules)
        };
        let (explicit_version, mut default_enabled, mut manifest_dependencies) =
            read_metadata(&path).map_err(|error| format!("Cannot load plugin: {error}"))?;
        let (path, version) = if let Some(checkout) = checkout {
            let version = match explicit_version {
                Some(version) => version,
                None => match remote_source {
                    Some((fetched, spec)) => fetched.plugin_version(spec).await?,
                    None => git::revision(checkout).await?,
                },
            };
            let path = git::cache_plugin(
                root,
                (&source.cache_market, name, &version),
                checkout,
                &path,
                self.rules,
            )
            .await?;
            (_, default_enabled, manifest_dependencies) = read_metadata(&path)
                .map_err(|error| format!("Cannot load cached plugin: {error}"))?;
            (path, version)
        } else {
            (path, explicit_version.unwrap_or_else(|| "unknown".into()))
        };
        Ok(Release {
            path,
            version,
            default_enabled,
            manifest_dependencies,
            command_source: None,
        })
    }

    pub(in crate::plugins) async fn update_plugin(
        self,
        plugin: &str,
        scope: Option<WriteScope>,
        as_json: bool,
        settings: &Settings,
        trust_workspace: bool,
    ) -> Result<(), String> {
        let result = self
            .apply_plugin_update(
                plugin,
                scope,
                install::DependencyPolicy::for_update(settings, trust_workspace),
            )
            .await;
        let details = match &result {
            Ok(result) => {
                json!({"plugin":plugin,"pluginId":result.id,"scope":result.scope.label(),
                    "version":result.version,"oldVersion":result.previous,"newVersion":result.version,
                    "updateOutcome":if result.changed {"updated"} else {"up_to_date"}})
            }
            Err(_) => json!({"plugin":plugin}),
        };
        let message = result.map(|result| result.message());
        report("update", as_json, &message, details)
    }

    pub(super) async fn apply_plugin_update(
        self,
        plugin: &str,
        scope: Option<WriteScope>,
        mut policy: install::DependencyPolicy<'_>,
    ) -> Result<Update, String> {
        let installed = self.installations()?;
        let (id, record, current) = self.find_installation(&installed, plugin, scope)?;
        let write_scope = WriteScope::from_record(current.scope)
            .ok_or("Plugin is managed and cannot be changed")?;
        let (name, market) = plugin_id(id).ok_or("Invalid plugin ID")?;
        let markets = self.catalog()?;
        let Some(registration) = markets.get(market) else {
            self.check_registered_marketplace(market, None)
                .map_err(|error| error.message)?;
            return Err(format!("Marketplace {market} not found"));
        };
        let source = self
            .install_source(registration, name, market)
            .map_err(|error| error.message)?
            .ok_or("Unsupported plugin source in the registered marketplace")?;
        let root = self.registry_root()?;
        let metadata = source.dependencies.clone();
        let release = self.prepare_release(&root, id, source).await?;
        let changed = current.version != release.version || current.install_path != release.path;
        if changed || current.command_source != release.command_source {
            Self::save_release(&root, id, &[record], &release)?;
        }
        policy.trust_workspace |= current.scope == Scope::Project;
        let dependencies =
            if policy
                .settings
                .installed_plugin_enabled(id, false, policy.trust_workspace)
            {
                let result = install::reconcile(
                    self,
                    &markets,
                    id,
                    write_scope,
                    &metadata,
                    release.manifest_dependencies.as_ref(),
                    policy,
                )
                .await;
                match result {
                    Ok(resolution) => resolution,
                    Err(error) if changed => install::Resolution::warning(error),
                    Err(error) => return Err(error),
                }
            } else {
                install::Resolution::default()
            };
        Ok(Update {
            id: id.to_owned(),
            scope: current.scope,
            previous: current.version,
            version: release.version,
            changed,
            dependencies,
        })
    }

    pub(super) fn save_release(
        root: &Path,
        id: &str,
        prior: &[&Value],
        release: &Release,
    ) -> Result<(), String> {
        let path = utf8_path(&release.path)?;
        update_settings_file(root, INSTALLED, |registry| {
            let changed = || io::Error::other("Plugin registration changed during update");
            let records = registry
                .get_mut("plugins")
                .and_then(|plugins| plugins.get_mut(id))
                .and_then(Value::as_array_mut)
                .ok_or_else(changed)?;
            for previous in prior {
                let current = records
                    .iter_mut()
                    .find(|entry| *entry == *previous)
                    .ok_or_else(changed)?;
                current["version"] = json!(release.version);
                current["installPath"] = json!(path);
                if let Some(command_source) = &release.command_source {
                    current["commandSource"] = command_source.to_json();
                } else if let Some(object) = current.as_object_mut() {
                    object.remove("commandSource");
                }
            }
            Ok(())
        })
        .map_err(|error| format!("Cannot update the installed plugin registry: {error}"))
    }
}
