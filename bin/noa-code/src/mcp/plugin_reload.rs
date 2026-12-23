use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use noa_code_tools::LocalPlugin;
use tokio::task::JoinSet;

use super::Connections;
use super::catalog::Catalog;
use super::changes::ConnectionAttempt;
use super::connection_policy::ConnectionPolicy;
use super::definition::{Definition, ProjectBlock, take_plugin_definitions};
use super::server_entry::{Inventory, ServerEntry};
use super::server_settings::ServerSettings;

#[derive(Debug, Default)]
pub struct PluginCacheImpact {
    pub added: BTreeSet<String>,
    pub removed: BTreeSet<String>,
    pub lsp_tool_change: Option<&'static str>,
}

pub enum PluginReloadMode {
    Replace(Option<PluginCacheImpact>),
    Register,
}

impl PluginReloadMode {
    pub fn replace(protects_cache: bool) -> Self {
        Self::Replace(protects_cache.then(PluginCacheImpact::default))
    }
}

impl PluginCacheImpact {
    pub fn notice(&self) -> String {
        if self.lsp_tool_change.is_some() {
            return "This reload changes the LSP tool. Run /reload-plugins --force to apply."
                .into();
        }
        let changed = self.added.union(&self.removed).cloned().collect::<Vec<_>>();
        format!(
            "This reload changes MCP tools ({}) and can invalidate the prompt cache. Run /reload-plugins --force to apply.",
            changed.join(", ")
        )
    }
}

impl Connections {
    pub async fn reload_plugins(
        &self,
        plugins: &[LocalPlugin],
        cwd: &Path,
        approvals: &ServerSettings,
        mode: PluginReloadMode,
    ) -> Result<(usize, BTreeMap<String, String>), PluginCacheImpact> {
        let Some(policy) = &self.policy else {
            if let PluginReloadMode::Replace(Some(impact)) = mode
                && impact.lsp_tool_change.is_some()
            {
                return Err(impact);
            }
            return Ok((0, BTreeMap::new()));
        };
        let mut catalog = Catalog::default();
        catalog.add_plugins(plugins, cwd);
        let registering = matches!(mode, PluginReloadMode::Register);
        let (count, attempts) =
            self.apply_plugin_reload(policy, catalog, approvals, registering, mode)?;
        if registering {
            for (_, attempt) in attempts {
                tokio::spawn(async move {
                    let _ = attempt.finish().await;
                });
            }
            return Ok((count, BTreeMap::new()));
        }
        let mut connections = JoinSet::new();
        for (label, attempt) in attempts {
            connections.spawn(async move { (label, attempt.finish().await) });
        }
        let mut errors = BTreeMap::new();
        while let Some(result) = connections.join_next().await {
            let (label, result) = result.expect("MCP plugin connection");
            if let Err(error) = result {
                errors.insert(label, error);
            }
        }
        Ok((count, errors))
    }

    fn apply_plugin_reload(
        &self,
        policy: &ConnectionPolicy,
        mut catalog: Catalog,
        approvals: &ServerSettings,
        registering: bool,
        mode: PluginReloadMode,
    ) -> Result<(usize, Vec<(String, ConnectionAttempt)>), PluginCacheImpact> {
        let mut inventory = self.inventory.write().expect("MCP servers");
        let Inventory { entries, disabled } = &mut *inventory;
        admit_plugin_definitions(
            entries,
            disabled,
            &mut catalog.definitions,
            catalog.plugin_order,
            policy,
            approvals,
            registering,
        );
        let stale = |name: &str, entry: &ServerEntry| {
            entry.definition.plugin.is_some()
                && (!registering || !entry.definition.startup_plugin)
                && catalog.definitions.get(name).is_none_or(|next| {
                    let block = next.project_block(name, approvals, None);
                    let changed_approval = block != entry.project_block
                        && !matches!(
                            (entry.project_block, block),
                            (None, Some(ProjectBlock::Approval))
                        );
                    entry.definition.plugin != next.plugin
                        || entry.definition.value != next.value
                        || entry.state == "failed"
                        || changed_approval
                })
        };
        if let PluginReloadMode::Replace(Some(mut impact)) = mode {
            for (name, entry) in entries.iter() {
                if stale(name, entry)
                    && (entry.state == "pending"
                        || entry.cached.is_some()
                        || entry.model_tools(policy).next().is_some())
                {
                    impact
                        .removed
                        .insert(entry.definition.label(name).to_owned());
                }
            }
            for (name, definition) in &catalog.definitions {
                let label = definition.label(name);
                if entries.get(name).is_none_or(|entry| stale(name, entry))
                    && !disabled.contains(name)
                    && !disabled.contains(label)
                    && definition.project_block(name, approvals, None).is_none()
                    && !definition.url_placeholder()
                {
                    impact.added.insert(label.to_owned());
                }
            }
            if !impact.added.is_empty()
                || !impact.removed.is_empty()
                || impact.lsp_tool_change.is_some()
            {
                return Err(impact);
            }
        }
        entries.retain(|name, entry| {
            if stale(name, entry) {
                entry.retire();
                false
            } else {
                true
            }
        });
        let count = catalog.definitions.len();
        let mut attempts = Vec::new();
        for (name, definition) in catalog.definitions {
            if entries.contains_key(&name) {
                continue;
            }
            let label = definition.label(&name).to_owned();
            if disabled.remove(&label) {
                disabled.insert(name.clone());
            }
            let definition = Arc::new(definition);
            let project_block = definition.project_block(&name, approvals, None);
            let entry = if disabled.contains(&name) || project_block.is_some() {
                Arc::new(ServerEntry::disabled(definition, project_block))
            } else if definition.url_placeholder() {
                Arc::new(ServerEntry::unavailable(definition, "pending", None))
            } else {
                let (entry, attempt) = self.connecting(&name, definition, false);
                attempts.push((label, attempt));
                entry
            };
            entries.insert(name, entry);
        }
        self.changes.notify_waiters();
        Ok((count, attempts))
    }
}

fn admit_plugin_definitions(
    entries: &BTreeMap<String, Arc<ServerEntry>>,
    disabled: &BTreeSet<String>,
    definitions: &mut BTreeMap<String, Definition>,
    plugin_order: Vec<String>,
    policy: &ConnectionPolicy,
    approvals: &ServerSettings,
    registering: bool,
) {
    let mut configured_endpoints: BTreeSet<_> = entries
        .values()
        .filter(|entry| {
            entry.state != "disabled"
                && (entry.definition.plugin.is_none()
                    || registering && entry.definition.startup_plugin)
        })
        .filter_map(|entry| entry.definition.connection_endpoint())
        .collect();
    for (name, definition) in take_plugin_definitions(definitions, plugin_order) {
        let label = definition.label(&name);
        let previous = entries.get(&name);
        if previous.is_some_and(|entry| entry.definition.plugin.is_none())
            || !definition.admitted_by(&name, &policy.admission)
            || !definition.admitted_by(&name, &approvals.admission)
        {
            continue;
        }
        if !(registering && previous.is_some_and(|entry| entry.definition.startup_plugin))
            && let Some(endpoint) = definition.connection_endpoint()
        {
            if configured_endpoints.contains(&endpoint) {
                continue;
            }
            let approved = match definition.project_block(&name, approvals, None) {
                None => true,
                Some(ProjectBlock::Approval) => previous.is_some_and(|entry| {
                    entry.project_block.is_none()
                        && entry.definition.plugin == definition.plugin
                        && entry.definition.value == definition.value
                }),
                _ => false,
            };
            if approved && !disabled.contains(&name) && !disabled.contains(label) {
                configured_endpoints.insert(endpoint);
            }
        }
        definitions.insert(name, definition);
    }
}
