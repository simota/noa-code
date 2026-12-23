use std::collections::BTreeMap;
use std::path::Path;

use noa_code_agent::InstructionSources;
use noa_code_tools::{InlinePluginFailure, LocalPlugin, PermissionRules};
use serde_json::{Value, json};

use super::dependencies::ReverseDependencies;
use super::{Entry, InstalledPlugin, Scope, WriteScope, manage, plugin_id};
use crate::{settings::Settings, tui};

mod dependency_filter;
mod discover;
mod installed;

pub use dependency_filter::DependencyReload;
pub(super) use dependency_filter::{LoadedPlugin, dependency_summary};

pub struct Catalog {
    pub active: Vec<LocalPlugin>,
    pub errors: Vec<String>,
    pub(crate) notices: Vec<String>,
    pub(super) active_sources: Vec<String>,
    pub(super) entries: Vec<Entry>,
    pub(super) inline_failures: Vec<InlinePluginFailure>,
    pub(super) reload_dependencies: Vec<(String, Scope)>,
    pub(super) reverse_dependencies: ReverseDependencies,
}

pub(super) async fn within_marketplace_deadline<T>(
    stage: impl std::future::Future<Output = Result<T, String>>,
    deadline: Option<std::time::Duration>,
) -> Result<T, String> {
    match deadline {
        Some(limit) => tokio::time::timeout(limit, stage).await.unwrap_or_else(|_| {
            Err(format!(
                "Adding marketplaces did not finish within {} ms; loading plugins from the marketplaces added so far",
                limit.as_millis()
            ))
        }),
        None => stage.await,
    }
}

#[derive(Default)]
pub(crate) struct ManagedPluginReport {
    pub changed: bool,
    pub errors: Vec<String>,
}

impl Catalog {
    pub(crate) fn has_managed_plugin_declarations(settings: &Settings) -> bool {
        !settings.managed_plugins.declared_marketplaces().is_empty()
            || settings
                .managed_plugins
                .plugin_states()
                .any(|(id, enabled)| enabled && plugin_id(id).is_some())
    }

    pub(crate) fn reconcile_managed_plugins<'a>(
        cwd: &'a Path,
        config: Option<&'a Path>,
        sources: InstructionSources,
        settings: &'a Settings,
        rules: &'a PermissionRules,
    ) -> futures_util::future::BoxFuture<'a, ManagedPluginReport> {
        Self::reconcile_within(cwd, config, sources, settings, rules, None)
    }

    pub(crate) fn reconcile_managed_plugins_synchronously<'a>(
        cwd: &'a Path,
        config: Option<&'a Path>,
        sources: InstructionSources,
        settings: &'a Settings,
        rules: &'a PermissionRules,
    ) -> futures_util::future::BoxFuture<'a, ManagedPluginReport> {
        let deadline = settings.sync_plugin_install_timeout();
        Self::reconcile_within(cwd, config, sources, settings, rules, deadline)
    }

    fn reconcile_within<'a>(
        cwd: &'a Path,
        config: Option<&'a Path>,
        sources: InstructionSources,
        settings: &'a Settings,
        rules: &'a PermissionRules,
        marketplace_deadline: Option<std::time::Duration>,
    ) -> futures_util::future::BoxFuture<'a, ManagedPluginReport> {
        Box::pin(async move {
            let network_disabled = settings
                .model_environment("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC")
                .is_some_and(|value| value == "1");
            let store = manage::Store::new(cwd, config, sources, rules)
                .with_managed(&settings.managed_plugins);
            let mut report = ManagedPluginReport::default();
            for result in [
                within_marketplace_deadline(
                    store.reconcile_marketplace_declarations(network_disabled),
                    marketplace_deadline,
                )
                .await,
                store.provision_managed_plugins(network_disabled).await,
            ] {
                match result {
                    Ok(changes) => {
                        report.changed |= changes.changed;
                        report.errors.extend(changes.errors);
                    }
                    Err(error) => report.errors.push(error),
                }
            }
            report
        })
    }

    fn session_entries<'a>(
        &'a self,
        cwd: &'a Path,
        sources: InstructionSources,
    ) -> impl Iterator<Item = &'a Entry> {
        self.entries
            .iter()
            .filter(move |entry| entry.install.applies(cwd, sources))
    }

    pub(crate) fn session_enablement(
        &self,
        cwd: &Path,
        sources: InstructionSources,
    ) -> BTreeMap<String, bool> {
        self.session_entries(cwd, sources)
            .map(|entry| (entry.id.clone(), entry.enabled))
            .collect()
    }

    pub(crate) fn installed_for_session(
        &self,
        cwd: &Path,
        sources: InstructionSources,
    ) -> Vec<InstalledPlugin> {
        self.entries
            .iter()
            .filter(|entry| {
                entry.install.scope == Scope::Session || entry.install.applies(cwd, sources)
            })
            .map(|entry| (entry.id.as_str(), entry))
            .collect::<BTreeMap<_, _>>()
            .into_values()
            .map(|entry| {
                let state = if entry.enabled { "on" } else { "off" };
                let write_scope =
                    WriteScope::from_record(entry.install.scope).filter(|_| !entry.locked);
                InstalledPlugin {
                    id: entry.id.clone(),
                    label: format!(
                        "{} · v{} · {} · {state}{}",
                        tui::safe_text(&entry.id),
                        tui::safe_text(&entry.install.version),
                        entry.install.scope.label(),
                        if entry.locked { " · managed" } else { "" },
                    ),
                    enabled: entry.enabled,
                    writable: write_scope.is_some(),
                    update_scope: plugin_id(&entry.id).and(write_scope),
                    install_path: entry.install.install_path.clone(),
                }
            })
            .collect()
    }

    pub(crate) fn configuration_entry(
        &self,
        id: &str,
        cwd: &Path,
        sources: InstructionSources,
    ) -> Result<InstalledPlugin, String> {
        if self
            .entries
            .iter()
            .any(|entry| entry.id == id && entry.install.scope == Scope::Session && entry.locked)
        {
            return Err(format!("Plugin {id:?} is blocked by managed settings"));
        }
        self.installed_for_session(cwd, sources)
            .into_iter()
            .find(|entry| entry.id == id)
            .ok_or_else(|| {
                format!("No installed plugin has the ID {id:?}. Use its full ID from noa-code plugin list.")
            })
    }

    pub(crate) fn session_list(
        &self,
        cwd: &Path,
        sources: InstructionSources,
        applied: &BTreeMap<String, bool>,
        filter: Option<bool>,
    ) -> String {
        let mut rows = self
            .session_entries(cwd, sources)
            .filter(|entry| filter.is_none_or(|enabled| entry.enabled == enabled))
            .map(|entry| {
                let state = if entry.enabled { "on" } else { "off" };
                let pending = entry.enabled != applied.get(&entry.id).copied().unwrap_or_default();
                let pending = if pending {
                    " · run /reload-plugins to apply"
                } else {
                    ""
                };
                format!(
                    "  {} (v{}, {}) {state}{pending}",
                    tui::safe_text(&entry.id),
                    tui::safe_text(&entry.install.version),
                    entry.install.scope.label(),
                )
            });
        if let Some(first) = rows.next() {
            let mut report = format!("Installed plugins:\n{first}");
            for row in rows {
                report.push('\n');
                report.push_str(&row);
            }
            report
        } else {
            match filter {
                Some(true) => "No enabled plugins.",
                Some(false) => "No disabled plugins.",
                None => "No plugins installed.",
            }
            .into()
        }
    }

    pub async fn reconcile_dependencies(
        &self,
        cwd: &Path,
        config: Option<&Path>,
        sources: InstructionSources,
        settings: &Settings,
        rules: &PermissionRules,
        trust_workspace: bool,
    ) -> DependencyReload {
        manage::Store::new(cwd, config, sources, rules)
            .with_managed(&settings.managed_plugins)
            .reload_dependencies(&self.reload_dependencies, settings, trust_workspace)
            .await
    }

    pub(crate) fn sdk_plugins(&self) -> Vec<Value> {
        self.active
            .iter()
            .zip(&self.active_sources)
            .map(|(plugin, source)| {
                let mut entry = json!({"name":plugin.name(),"path":plugin.root().to_string_lossy(),"source":source});
                if let Some(version) = plugin.version() {
                    entry["version"] = json!(version);
                }
                entry
            })
            .collect()
    }
}
