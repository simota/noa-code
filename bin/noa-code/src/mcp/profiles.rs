use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noa_code_agent::InstructionSources;
use noa_code_core::Tool;
use noa_code_tools::{Approval, PermissionMode};
use serde_json::Value;
use tokio::sync::{OnceCell, Semaphore};
use tokio::task::JoinSet;

use crate::settings::managed::Customization;
use crate::settings::{DirectorySettings, Settings};
use crate::tool_selection::Selection;

use super::catalog::{Catalog, ProfileAccess, ProfileServers};
use super::connection_policy::ConnectionPolicy;
use super::connector::remote_kind;
use super::definition::{Definition, ProjectBlock};
use super::explicit_servers::ExplicitServers;
use super::server_entry::ServerEntry;
use super::{
    Connections, DEFAULT_LOCAL_CONNECTION_BATCH_SIZE, DEFAULT_REMOTE_CONNECTION_BATCH_SIZE,
    connection_batch_size,
};

type ProfileDefinitions = BTreeMap<String, (Arc<Definition>, Option<ProjectBlock>)>;

pub(super) struct ProfileReference {
    definition: Arc<Definition>,
    project_block: Option<ProjectBlock>,
}

pub(super) struct ProfileConnection {
    pub(super) cwd: PathBuf,
    pub(super) name: String,
    pub(super) definition: Arc<Definition>,
    pub(super) entry: OnceCell<Arc<ServerEntry>>,
}

impl ProfileConnection {
    async fn discover(&self, policy: &ConnectionPolicy, slots: &Semaphore) -> Arc<ServerEntry> {
        self.entry
            .get_or_init(|| async {
                let entry = policy
                    .discover(&self.name, self.definition.clone(), &self.cwd, slots)
                    .await;
                Arc::new(entry)
            })
            .await
            .clone()
    }
}

impl Drop for ProfileConnection {
    fn drop(&mut self) {
        if let Some(entry) = self.entry.get() {
            entry.retire();
        }
    }
}

pub(crate) struct ProfileConnections {
    connections: Connections,
    leases: Vec<Arc<ProfileConnection>>,
}

impl ProfileConnections {
    fn report_unavailable_servers(&self) {
        for (name, entry) in &self
            .connections
            .inventory
            .read()
            .expect("MCP servers")
            .entries
        {
            if matches!(entry.state, "failed" | "needs-auth" | "disabled") {
                eprintln!("noa-code: Agent MCP server {name} is {}.", entry.state);
            }
        }
    }

    pub(crate) fn connections(&self) -> &Connections {
        &self.connections
    }

    pub(crate) fn server_names(&self) -> BTreeSet<String> {
        let inventory = self.connections.inventory.read().expect("MCP servers");
        inventory
            .entries
            .iter()
            .filter(|(_, entry)| entry.state == "connected")
            .map(|(name, _)| name.clone())
            .collect()
    }

    pub(crate) fn model_tools(&self, parent: Option<&Connections>) -> Vec<Box<dyn Tool>> {
        let resources = parent.map_or_else(BTreeMap::new, Connections::model_resources);
        let (candidates, mut tools) = self.connections.model_inventory_with_resources(resources);
        tools.extend(candidates.into_iter().map(|candidate| candidate.tool));
        tools
    }
}

impl Connections {
    pub(crate) fn for_agent_profiles(
        cwd: &Path,
        settings: &Settings,
        directories: &Arc<DirectorySettings>,
        mode: PermissionMode,
        selection: &Selection,
        approve: Approval,
    ) -> Self {
        if settings.managed_plugins.locks(Customization::Mcp) {
            return Self::default();
        }
        let config = crate::claude_config_dir();
        let load = |strict| {
            Catalog::load(
                cwd,
                config.as_deref(),
                InstructionSources::ALL,
                &settings.permissions,
                ExplicitServers::default(),
                strict,
            )
        };
        let mut catalog = match load(false) {
            Ok(catalog) => catalog,
            Err(error) => {
                eprintln!("noa-code: Cannot load named agent MCP servers: {error}");
                load(true).expect("empty MCP catalog")
            }
        };
        let references = std::mem::take(&mut catalog.definitions)
            .into_iter()
            .map(|(name, definition)| {
                let project_block = definition.project_block(
                    &name,
                    &settings.mcp,
                    catalog.project_choices.choice(&name),
                );
                (
                    name,
                    ProfileReference {
                        definition: Arc::new(definition),
                        project_block,
                    },
                )
            })
            .collect();
        let (mut connections, _) = catalog.with_elicitation(directories, false, true).start(
            cwd,
            &settings.permissions,
            mode,
            selection,
            &settings.mcp,
            (approve, approve),
        );
        connections.profile_references = Some(Arc::new(references));
        connections
    }

    pub(crate) async fn profile_scope(
        &self,
        profile: ProfileServers<'_>,
        cwd: &Path,
        settings: &Settings,
    ) -> Option<ProfileConnections> {
        let policy = self.policy.as_ref()?;
        if policy.mode == PermissionMode::ReadOnly {
            return None;
        }
        let mut definitions = self.referenced_profile_definitions(policy, &profile, settings);
        let catalog = self.profile_catalog(policy, profile, settings, &definitions);
        definitions.extend(
            catalog
                .definitions
                .into_iter()
                .map(|(name, definition)| (name, (Arc::new(definition), None))),
        );
        if definitions.is_empty() {
            return None;
        }
        let mut scope = ProfileConnections {
            connections: Connections {
                policy: Some(policy.clone()),
                ..Connections::default()
            },
            leases: Vec::new(),
        };
        let mut startup = JoinSet::new();
        let local_slots = Arc::new(Semaphore::new(connection_batch_size(
            settings,
            "MCP_SERVER_CONNECTION_BATCH_SIZE",
            DEFAULT_LOCAL_CONNECTION_BATCH_SIZE,
        )));
        let remote_slots = Arc::new(Semaphore::new(connection_batch_size(
            settings,
            "MCP_REMOTE_SERVER_CONNECTION_BATCH_SIZE",
            DEFAULT_REMOTE_CONNECTION_BATCH_SIZE,
        )));
        for (name, (definition, project_block)) in definitions {
            if project_block.is_some() || catalog.disabled.contains(&name) {
                scope.connections.insert(
                    name,
                    Arc::new(ServerEntry::disabled(definition, project_block)),
                );
                continue;
            }
            let slots = if matches!(remote_kind(&definition.value), Ok(Some(_))) {
                remote_slots.clone()
            } else {
                local_slots.clone()
            };
            let lease = policy.profile_connection(cwd, name, definition);
            let policy = policy.clone();
            startup.spawn(async move {
                let entry = lease.discover(&policy, &slots).await;
                (lease, entry)
            });
        }
        let timeout = settings
            .model_environment("MCP_TIMEOUT")
            .and_then(|value| value.parse().ok())
            .unwrap_or(30_000);
        if tokio::time::timeout(Duration::from_millis(timeout), async {
            while let Some(result) = startup.join_next().await {
                match result {
                    Ok((lease, entry)) => {
                        let connected = entry.state == "connected";
                        scope.connections.insert(lease.name.clone(), entry);
                        if connected {
                            scope.leases.push(lease);
                        }
                    }
                    Err(_) => eprintln!("noa-code: Agent MCP discovery task failed."),
                }
            }
        })
        .await
        .is_err()
        {
            eprintln!("noa-code: Agent MCP discovery timed out.");
        }
        scope.report_unavailable_servers();
        Some(scope)
    }

    fn referenced_profile_definitions(
        &self,
        policy: &ConnectionPolicy,
        profile: &ProfileServers<'_>,
        settings: &Settings,
    ) -> ProfileDefinitions {
        let mut definitions = BTreeMap::new();
        if let Some(references) = &self.profile_references
            && profile.trusted
            && match policy.profile_access {
                ProfileAccess::FilesAndExplicit => true,
                ProfileAccess::ExplicitOnly => profile.explicit,
                ProfileAccess::Disabled => false,
            }
        {
            for name in profile.entries.iter().filter_map(Value::as_str) {
                let Some(reference) = references.get(name) else {
                    continue;
                };
                let definition = &reference.definition;
                if definition.admitted_by(name, &policy.admission)
                    && definition.admitted_by(name, &settings.mcp.admission)
                {
                    definitions.insert(
                        name.to_owned(),
                        (definition.clone(), reference.project_block),
                    );
                }
            }
        }
        definitions
    }

    fn profile_catalog(
        &self,
        policy: &ConnectionPolicy,
        profile: ProfileServers<'_>,
        settings: &Settings,
        definitions: &ProfileDefinitions,
    ) -> Catalog {
        let inventory = self.inventory.read().expect("MCP servers");
        let mut catalog = Catalog {
            disabled: inventory.disabled.clone(),
            profile_access: policy.profile_access,
            ..Catalog::default()
        };
        catalog.add_profile_servers(
            profile,
            |name| inventory.key(name).is_some() || definitions.contains_key(name),
            |name, config| {
                policy.admission.allows(name, config) && settings.mcp.admission.allows(name, config)
            },
        );
        catalog
    }
}
