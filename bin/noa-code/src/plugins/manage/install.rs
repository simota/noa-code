use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::{
    DependencyMetadata, Failure, INSTALLED, InstallLocation, InstallSource, Installation, Release,
    Scope, Store, WriteScope, entry_object, plugin_id, project_root, update_settings_file,
    utf8_path,
};
use crate::plugins::dependencies::Dependency;
use crate::plugins::installed_plugin;
use crate::settings::Settings;

const MAX_DEPENDENCIES: usize = 128;
const MAX_DEPTH: usize = 32;

pub(super) struct Installed {
    pub(super) id: String,
    resolution: Resolution,
}

#[derive(Default)]
pub(super) struct Resolution {
    added: Vec<String>,
    warnings: Vec<String>,
    disabled: Vec<String>,
}

impl Installed {
    pub(super) fn message(&self, scope: &str) -> String {
        let mut message = format!(
            "Successfully installed plugin: {} (scope: {scope})",
            self.id
        );
        self.resolution.append_to(&mut message);
        message
    }
}

impl Resolution {
    pub(super) fn append_to(&self, message: &mut String) {
        message.push_str(&super::super::dependency_summary(&self.added));
        for warning in &self.warnings {
            message.push_str(&format!(". Warning: {warning}"));
        }
        if !self.disabled.is_empty() {
            message.push_str(&format!(
                ". Disabled dependencies: {}",
                self.disabled.join(", ")
            ));
        }
    }

    pub(super) fn warning(message: String) -> Self {
        Self {
            warnings: vec![message],
            ..Self::default()
        }
    }

    pub(super) fn into_parts(self) -> (Vec<String>, Vec<String>) {
        (self.added, self.warnings)
    }

    pub(super) fn has_additions(&self) -> bool {
        !self.added.is_empty()
    }
}

#[derive(Clone, Copy)]
pub(super) struct DependencyPolicy<'a> {
    pub(super) settings: &'a Settings,
    pub(super) trust_workspace: bool,
    pub(super) network_disabled: bool,
}

impl<'a> DependencyPolicy<'a> {
    pub(super) fn for_update(settings: &'a Settings, trust_workspace: bool) -> Self {
        Self {
            settings,
            trust_workspace,
            network_disabled: super::refresh::install_refresh_disabled(settings),
        }
    }
}

struct Change {
    id: String,
    prior: Option<Value>,
    record: Value,
    enabled: bool,
}

#[derive(Clone, Copy)]
enum Target {
    Settings(WriteScope),
    Managed { network_disabled: bool },
}

impl Target {
    fn scope(self) -> Scope {
        match self {
            Self::Settings(scope) => scope.record_scope(),
            Self::Managed { .. } => Scope::Managed,
        }
    }
}

struct Plan<'a, 'b> {
    store: Store<'a>,
    root: PathBuf,
    target: Target,
    project: Value,
    marketplaces: &'b Map<String, Value>,
    installed: Map<String, Value>,
    enabled: Map<String, Value>,
    root_market: String,
    allowed_markets: Vec<String>,
    path: Vec<String>,
    changes: Vec<Change>,
    resolution: Resolution,
    policy: Option<DependencyPolicy<'b>>,
}

pub(super) async fn install(
    store: Store<'_>,
    marketplaces: Map<String, Value>,
    id: String,
    source: InstallSource,
    scope: WriteScope,
) -> Result<Installed, Failure> {
    let mut plan = Plan::new(
        store,
        &marketplaces,
        &id,
        Target::Settings(scope),
        &source.dependencies,
    )?;
    plan.visit(&id, source, true)
        .await
        .map_err(|message| Failure {
            message,
            code: (!plan.path.is_empty()).then_some("dependency_resolution_failed"),
        })?;
    plan.apply()?;
    Ok(Installed {
        id,
        resolution: plan.resolution,
    })
}

pub(super) async fn provision_managed(
    store: Store<'_>,
    marketplaces: &Map<String, Value>,
    id: &str,
    source: InstallSource,
    network_disabled: bool,
) -> Result<(bool, Resolution), String> {
    let mut plan = Plan::new(
        store,
        marketplaces,
        id,
        Target::Managed { network_disabled },
        &source.dependencies,
    )?;
    let namespace = source.cache_market.clone();
    plan.visit(id, source, true).await?;
    plan.update_managed_owners(id, &namespace);
    let changed = plan
        .changes
        .iter()
        .any(|change| change.prior.as_ref() != Some(&change.record));
    plan.apply()?;
    Ok((changed, plan.resolution))
}

pub(super) async fn reconcile(
    store: Store<'_>,
    marketplaces: &Map<String, Value>,
    id: &str,
    scope: WriteScope,
    metadata: &DependencyMetadata,
    manifest: Option<&Value>,
    policy: DependencyPolicy<'_>,
) -> Result<Resolution, String> {
    let requirements = requirements(id, metadata.entry.as_ref(), manifest)?;
    if requirements.is_empty() {
        return Ok(Resolution::default());
    }
    let mut plan = Plan::new(store, marketplaces, id, Target::Settings(scope), metadata)?;
    plan.policy = Some(policy);
    if policy.network_disabled {
        let mut unresolved: Vec<_> = requirements
            .iter()
            .map(|(dep, _)| dep.id.as_str())
            .filter(|id| !plan.is_present(id))
            .collect();
        unresolved.sort_unstable();
        unresolved.dedup();
        if !unresolved.is_empty() {
            plan.resolution.warnings.push(format!(
                "Unresolved dependencies: {}. Dependencies are not installed while non-essential traffic is turned off",
                unresolved.join(", ")
            ));
        }
    } else {
        plan.resolve(id, requirements).await?;
        plan.apply()?;
    }
    Ok(plan.resolution)
}

fn requirements(
    id: &str,
    entry: Option<&Value>,
    manifest: Option<&Value>,
) -> Result<Vec<(Dependency, bool)>, String> {
    let marketplace = plugin_id(id).expect("validated plugin id").1;
    let entry = Dependency::read_list(entry, marketplace)?;
    let manifest = Dependency::read_list(manifest, marketplace)?;
    Ok(entry
        .into_iter()
        .map(|dependency| (dependency, true))
        .chain(manifest.into_iter().map(|dependency| (dependency, false)))
        .collect())
}

impl<'a, 'b> Plan<'a, 'b> {
    fn new(
        store: Store<'a>,
        marketplaces: &'b Map<String, Value>,
        id: &str,
        target: Target,
        metadata: &DependencyMetadata,
    ) -> Result<Self, String> {
        let enabled = match target {
            Target::Settings(scope) => match store.read_scope(scope)?.get("enabledPlugins") {
                Some(Value::Object(entries)) => entries.clone(),
                Some(_) => return Err("Expected an enabledPlugins object".into()),
                None => Map::new(),
            },
            Target::Managed { .. } => Map::new(),
        };
        Ok(Self {
            store,
            root: store
                .registry_root()?
                .canonicalize()
                .map_err(|error| format!("Cannot open the plugin registry: {error}"))?,
            target,
            project: match target.scope() {
                Scope::Project | Scope::Local => json!(utf8_path(project_root(store.cwd))?),
                _ => Value::Null,
            },
            marketplaces,
            installed: store.installations()?,
            enabled,
            root_market: plugin_id(id).expect("validated plugin id").1.to_owned(),
            allowed_markets: metadata.allowed_markets.clone(),
            path: Vec::new(),
            changes: Vec::new(),
            resolution: Resolution::default(),
            policy: None,
        })
    }

    fn record(&self, id: &str) -> Option<&Value> {
        self.installed.get(id)?.as_array()?.iter().find(|record| {
            record["scope"] == self.target.scope().label() && record["projectPath"] == self.project
        })
    }

    fn is_present(&self, id: &str) -> bool {
        let Some(policy) = self.policy else {
            return self.record(id).is_some()
                && self.enabled.get(id).and_then(Value::as_bool) == Some(true);
        };
        let mut applicable = self
            .installed
            .get(id)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(super::Installation::parse)
            .filter(|record| record.applies(self.store.cwd, self.store.sources))
            .peekable();
        applicable.peek().is_some()
            && policy.settings.installed_plugin_enabled(
                id,
                self.enabled.get(id).and_then(Value::as_bool) == Some(true),
                policy.trust_workspace
                    || applicable.any(|record| record.scope == super::Scope::Project),
            )
    }

    fn is_disabled(&self, id: &str) -> bool {
        self.policy.is_some_and(|policy| {
            !policy
                .settings
                .installed_plugin_enabled(id, true, policy.trust_workspace)
        })
    }

    fn approved_managed_dependency(&self, id: &str) -> Result<bool, String> {
        if !matches!(self.target, Target::Managed { .. }) {
            return Ok(false);
        }
        let policy = self.store.marketplace_policy()?;
        Ok(policy.plugin_state(id) == Some(true)
            || self
                .record(id)
                .and_then(Installation::parse)
                .is_some_and(|record| {
                    record.managed_enabled(id, &policy, self.marketplaces) == Some(true)
                        && self.cached_release(id).is_some()
                }))
    }

    async fn resolve(
        &mut self,
        id: &str,
        requirements: Vec<(Dependency, bool)>,
    ) -> Result<(), String> {
        self.path.push(id.into());
        for (dependency, required) in requirements {
            self.visit_dependency(id, dependency, required).await?;
        }
        self.path.pop();
        Ok(())
    }

    async fn visit(
        &mut self,
        id: &str,
        source: InstallSource,
        explicit: bool,
    ) -> Result<(), String> {
        let entry = source.dependencies.entry.clone();
        let release = match self.target {
            Target::Managed { network_disabled } => {
                if let Some(release) = self.cached_release(id) {
                    release
                } else if network_disabled && matches!(source.location, InstallLocation::Remote(_))
                {
                    return Err(format!(
                        "Cannot download {id:?} while non-essential traffic is turned off"
                    ));
                } else {
                    self.store.prepare_release(&self.root, id, source).await?
                }
            }
            Target::Settings(_) => self.store.prepare_release(&self.root, id, source).await?,
        };
        self.resolve(
            id,
            requirements(id, entry.as_ref(), release.manifest_dependencies.as_ref())?,
        )
        .await?;
        let prior = self.record(id).cloned();
        let mut record = match &prior {
            Some(prior) => prior.clone(),
            None => {
                let mut row = json!({
                    "scope":self.target.scope().label(),
                    "version":release.version,
                    "installPath":utf8_path(&release.path)?,
                });
                if !self.project.is_null() {
                    row["projectPath"] = self.project.clone();
                }
                if !explicit {
                    row["auto"] = json!(true);
                }
                row
            }
        };
        if matches!(self.target, Target::Managed { .. }) || release.command_source.is_some() {
            record["installPath"] = json!(utf8_path(&release.path)?);
            record["version"] = json!(release.version);
        }
        if let Some(command_source) = &release.command_source {
            record["commandSource"] = command_source.to_json();
        } else if matches!(self.target, Target::Managed { .. })
            && let Some(object) = record.as_object_mut()
        {
            object.remove("commandSource");
        }
        if explicit {
            record
                .as_object_mut()
                .expect("validated scoped install row")
                .remove("auto");
        }
        self.changes.push(Change {
            id: id.into(),
            prior,
            record,
            enabled: !explicit || release.default_enabled,
        });
        Ok(())
    }

    fn cached_release(&self, id: &str) -> Option<Release> {
        let records = self.installed.get(id)?.as_array()?;
        for scope in [Scope::Managed, Scope::User] {
            if let Some(record) = records
                .iter()
                .filter_map(Installation::parse)
                .find(|record| record.scope == scope)
                && let Ok((plugin, in_place)) = installed_plugin(
                    (&self.root, self.store.cwd),
                    id,
                    &record,
                    self.marketplaces,
                    self.store.rules,
                )
            {
                let version = if in_place || record.version == "unknown" {
                    plugin.version().unwrap_or("unknown").to_owned()
                } else {
                    record.version
                };
                return Some(Release {
                    path: plugin.root().to_owned(),
                    version,
                    default_enabled: true,
                    manifest_dependencies: plugin.dependencies().cloned(),
                    command_source: record.command_source,
                });
            }
        }
        None
    }

    fn update_managed_owners(&mut self, owner: &str, namespace: &str) {
        for change in &mut self.changes {
            let owners = change
                .record
                .as_object_mut()
                .expect("scoped installation record");
            let owners = owners
                .entry("managedEnabledBy")
                .or_insert_with(|| json!({}));
            if !owners.is_object() {
                *owners = json!({});
            }
            owners[owner] = json!(namespace);
        }
        for id in self.installed.keys() {
            if !self.changes.iter().any(|change| &change.id == id)
                && let Some(prior) = self.record(id)
                && prior["managedEnabledBy"].get(owner).is_some()
            {
                let mut record = prior.clone();
                record["managedEnabledBy"]
                    .as_object_mut()
                    .expect("managed owners object")
                    .remove(owner);
                self.changes.push(Change {
                    id: id.clone(),
                    prior: Some(prior.clone()),
                    record,
                    enabled: false,
                });
            }
        }
    }

    async fn visit_dependency(
        &mut self,
        parent: &str,
        dependency: Dependency,
        required: bool,
    ) -> Result<(), String> {
        let id = &dependency.id;
        let (name, market) = plugin_id(id).expect("validated dependency id");
        if let Some(first) = self.path.iter().position(|active| active == id) {
            if required {
                let path = self.path[first..]
                    .iter()
                    .map(String::as_str)
                    .chain([id.as_str()])
                    .collect::<Vec<_>>()
                    .join(" → ");
                return Err(format!("Dependency cycle: {path}"));
            }
            return Ok(());
        }
        let registration = self.marketplaces.get(market);
        let policy = self.store.check_plugin_installable(id).and_then(|()| {
            self.store
                .check_registered_marketplace(market, registration)
        });
        if policy.is_ok()
            && (self.changes.iter().any(|change| &change.id == id)
                || matches!(self.target, Target::Settings(_)) && self.is_present(id))
        {
            return Ok(());
        }
        if self.is_disabled(id) {
            if !self.resolution.disabled.contains(id) {
                self.resolution.disabled.push(id.clone());
            }
            return Ok(());
        }
        let blocked = market != self.root_market
            && !self.allowed_markets.iter().any(|allowed| allowed == market);
        let source = if let Err(error) = policy {
            Err(error.message)
        } else if blocked && !self.approved_managed_dependency(id)? {
            Err(format!(
                "is in marketplace {market:?}, which is not in the allowlist. Install it manually first or add the marketplace to allowCrossMarketplaceDependenciesOn in the root marketplace"
            ))
        } else {
            match registration {
                Some(registration) => self
                    .store
                    .install_source(registration, name, market)
                    .map_err(|error| error.message)
                    .and_then(|source| {
                        source.ok_or_else(|| "uses an unsupported plugin source".into())
                    }),
                None => Err(format!("not found. Is the {market:?} marketplace added?")),
            }
        };
        let source = match source {
            Ok(source) => source,
            Err(error) if required => {
                return Err(format!("Dependency {id:?} (required by {parent}) {error}"));
            }
            Err(error) => {
                self.resolution.warnings.push(format!("dependency {id:?} was not installed ({error}). {parent:?} will not load without it"));
                return Ok(());
            }
        };
        if matches!(source.location, InstallLocation::Command(_))
            || super::automatic::needs_individual_update(&source.entry)
        {
            let message = format!(
                "uses a command or headersHelper source and cannot be installed automatically as a dependency. Install it first with `noa-code plugin install {id}`"
            );
            if required {
                return Err(format!(
                    "Dependency {id:?} (required by {parent}) {message}"
                ));
            }
            self.resolution.warnings.push(format!(
                "dependency {id:?} was not installed ({message}). {parent:?} will not load without it"
            ));
            return Ok(());
        }
        if let Some(version) = dependency.version
            && matches!(source.location, InstallLocation::Remote(_))
            && !(matches!(self.target, Target::Managed { .. }) && self.cached_release(id).is_some())
        {
            return Err(format!(
                "Dependency {id:?} requires {version:?}; version-constrained Git resolution is unavailable"
            ));
        }
        if self.path.len() >= MAX_DEPTH || self.resolution.added.len() >= MAX_DEPENDENCIES {
            return Err("Plugin dependency graph exceeds the supported size".into());
        }
        self.resolution.added.push(name.into());
        Box::pin(self.visit(id, source, false)).await
    }

    fn apply(&self) -> Result<(), String> {
        if self.changes.is_empty() {
            return Ok(());
        }
        apply_records(&self.root, &self.changes, false)
            .map_err(|error| format!("Cannot save the installed plugin registry: {error}"))?;
        let Target::Settings(scope) = self.target else {
            return Ok(());
        };
        if let Err(error) = self
            .store
            .change_setting(scope, "enabledPlugins", |settings| {
                for change in &self.changes {
                    settings.insert(change.id.clone(), json!(change.enabled));
                }
                Ok(())
            })
        {
            return match apply_records(&self.root, &self.changes, true) {
                Ok(()) => Err(error),
                Err(rollback) => Err(format!(
                    "{error}. Cannot restore plugin registrations: {rollback}"
                )),
            };
        }
        Ok(())
    }
}

fn apply_records(root: &Path, changes: &[Change], rollback: bool) -> io::Result<()> {
    let changes: Vec<_> = changes
        .iter()
        .filter(|change| change.prior.as_ref() != Some(&change.record))
        .collect();
    if changes.is_empty() {
        return Ok(());
    }
    update_settings_file(root, INSTALLED, |registry| {
        if registry.is_empty() && !rollback {
            registry.insert("version".into(), json!(2));
        } else if registry["version"] != 2 {
            return Err(io::Error::other(
                "Unsupported installed plugin registry version",
            ));
        }
        let entries = entry_object(registry, "plugins")?;
        for change in changes {
            let records = entries
                .entry(change.id.clone())
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or_else(|| io::Error::other("Expected an array of installation records"))?;
            let position = records.iter().position(|record| {
                record["scope"] == change.record["scope"]
                    && record["projectPath"] == change.record["projectPath"]
            });
            let (previous, replacement) = if rollback {
                (Some(&change.record), change.prior.as_ref())
            } else {
                (change.prior.as_ref(), Some(&change.record))
            };
            if position.map(|i| &records[i]) != previous {
                return Err(io::Error::other(
                    "Plugin registration changed during install",
                ));
            }
            match (position, replacement) {
                (Some(index), Some(record)) => records[index] = record.clone(),
                (Some(index), None) => {
                    records.remove(index);
                }
                (None, Some(record)) => records.push(record.clone()),
                (None, None) => unreachable!("installation changes always contain a record"),
            }
            if records.is_empty() {
                entries.remove(&change.id);
            }
        }
        Ok(())
    })
}
