use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, Weak};

use noa_code_agent::InstructionSources;
use noa_code_tools::{Approval, LocalPlugin, PermissionMode, PermissionRules, mcp};
use serde_json::{Map, Value};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::settings::{DirectorySettings, Settings};
use crate::tool_selection::Selection;

use super::config_files::{optional_config, project_config_files};
use super::connection_policy::ConnectionPolicy;
use super::definition::{
    Declaration, Definition, PluginServer, ProjectBlock, take_plugin_definitions,
};
use super::explicit_servers::{ExplicitServers, read_definitions};
use super::server_entry::{Inventory, ServerEntry};
use super::server_names::{reserved_server_name, server_name};
use super::server_settings::{ProjectChoices, ProjectPreferences, ServerSettings};
use super::{
    Connections, DEFAULT_LOCAL_CONNECTION_BATCH_SIZE, DEFAULT_REMOTE_CONNECTION_BATCH_SIZE, cache,
    channels, connection_batch_size, parse_max_mcp_description_length, policy, sdk,
};

pub(super) type ReservedServers = BTreeSet<(&'static str, String)>;
type ShadowedServers = BTreeMap<String, BTreeMap<&'static str, Definition>>;

#[derive(Default)]
pub struct Catalog {
    pub(super) definitions: BTreeMap<String, Definition>,
    pub(super) plugin_order: Vec<String>,
    pub(super) reserved: ReservedServers,
    pub(super) preferences: Option<ProjectPreferences>,
    pub(super) config_home: Option<PathBuf>,
    pub(super) disabled: BTreeSet<String>,
    pub(super) project_choices: ProjectChoices,
    pub(super) project_approval_dialog: Option<bool>,
    pub(super) sdk_host: Option<sdk::Host>,
    pub(super) elicitation_hooks: Weak<DirectorySettings>,
    pub(super) elicitation_terminal: bool,
    pub(super) interactive_list_updates: bool,
    pub(super) mcp_skills: Option<crate::settings::PermissionFiles>,
    pub(super) cancel_unanswered_elicitation: bool,
    pub(super) cache: Option<cache::Store>,
    pub(super) profile_access: ProfileAccess,
    pub(super) channels: Option<channels::Session>,
    pub(super) local_batch_size: Option<usize>,
    pub(super) remote_batch_size: Option<usize>,
    pub(super) allowlist_stdio_env: bool,
    pub(super) max_description_chars: Option<usize>,
    pub(super) sdk_no_prefix: bool,
    pub(super) session_id: Option<String>,
    #[cfg(test)]
    pub(super) test_connector: Option<TestConnector>,
}

#[derive(Clone, Copy, Default)]
pub(crate) enum ProfileAccess {
    #[default]
    FilesAndExplicit,
    ExplicitOnly,
    Disabled,
}

pub(crate) struct ProfileServers<'a> {
    pub(crate) entries: &'a [Value],
    pub(crate) trusted: bool,
    pub(crate) explicit: bool,
    pub(crate) workspace: Option<&'a Path>,
}

#[cfg(test)]
pub(super) type TestConnector = Arc<dyn Fn() -> Box<dyn mcp::Connector> + Send + Sync>;

impl Catalog {
    pub(crate) fn with_channels(
        mut self,
        entries: BTreeMap<channels::Entry, channels::Approval>,
    ) -> Self {
        self.channels = channels::Session::new(entries);
        self
    }

    pub(crate) fn with_environment(mut self, settings: &Settings) -> Self {
        self.local_batch_size = Some(connection_batch_size(
            settings,
            "MCP_SERVER_CONNECTION_BATCH_SIZE",
            DEFAULT_LOCAL_CONNECTION_BATCH_SIZE,
        ));
        self.remote_batch_size = Some(connection_batch_size(
            settings,
            "MCP_REMOTE_SERVER_CONNECTION_BATCH_SIZE",
            DEFAULT_REMOTE_CONNECTION_BATCH_SIZE,
        ));
        self.allowlist_stdio_env = settings
            .model_environment("CLAUDE_CODE_MCP_ALLOWLIST_ENV")
            .as_deref()
            == Some("1");
        self.max_description_chars = settings
            .model_environment("CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH")
            .as_deref()
            .and_then(parse_max_mcp_description_length);
        self.sdk_no_prefix = settings
            .model_environment("CLAUDE_AGENT_SDK_MCP_NO_PREFIX")
            .as_deref()
            == Some("1");
        self
    }

    pub(crate) fn with_project_approval_dialog(mut self, rich: Option<bool>) -> Self {
        self.project_approval_dialog = rich;
        self
    }

    pub(crate) fn with_interactive_list_updates(mut self, enabled: bool) -> Self {
        self.interactive_list_updates = enabled;
        self
    }

    pub(crate) fn with_mcp_skills(
        mut self,
        permissions: Option<crate::settings::PermissionFiles>,
    ) -> Self {
        self.mcp_skills = permissions;
        self
    }

    pub(crate) fn from_explicit(explicit: ExplicitServers) -> Self {
        Self {
            definitions: explicit.definitions,
            reserved: explicit.reserved,
            ..Self::default()
        }
    }

    pub(crate) fn with_sdk_host(mut self, host: Option<sdk::Host>) -> Self {
        self.sdk_host = host;
        self
    }

    pub(crate) fn with_session_id(mut self, id: Option<String>) -> Self {
        self.session_id = id;
        self
    }

    pub(crate) fn with_elicitation(
        mut self,
        directories: &Arc<DirectorySettings>,
        terminal: bool,
        cancel_unanswered: bool,
    ) -> Self {
        self.elicitation_hooks = Arc::downgrade(directories);
        self.elicitation_terminal = terminal;
        self.cancel_unanswered_elicitation = cancel_unanswered;
        self
    }

    pub(crate) fn with_profile_access(mut self, access: ProfileAccess) -> Self {
        self.profile_access = access;
        self
    }

    pub(crate) fn with_profile_servers(
        mut self,
        profile: Option<ProfileServers<'_>>,
        settings: &ServerSettings,
    ) -> Self {
        if let Some(profile) = profile {
            self.add_profile_servers(
                profile,
                |_| false,
                |name, config| settings.admission.allows(name, config),
            );
        }
        self
    }

    pub(super) fn add_profile_servers(
        &mut self,
        profile: ProfileServers<'_>,
        reserved: impl Fn(&str) -> bool,
        admitted: impl Fn(&str, &Value) -> bool,
    ) {
        let configs = profile
            .entries
            .iter()
            .filter_map(Value::as_object)
            .flat_map(|config| config.iter());
        for (name, config) in configs.filter(|(name, _)| server_name(name)) {
            let skip = match self.profile_access {
                ProfileAccess::Disabled => Some("disabled in this session"),
                ProfileAccess::ExplicitOnly if !profile.explicit => {
                    Some("requires an agent supplied explicitly by the caller")
                }
                _ if !profile.trusted => Some("the agent's workspace has no saved trust"),
                _ if reserved_server_name(name) => Some("the name is reserved"),
                _ if self.definitions.contains_key(name) || reserved(name) => {
                    Some("the session already configures this server name")
                }
                _ if !admitted(name, config) => Some(policy::BLOCKED),
                _ => None,
            };
            if let Some(reason) = skip {
                eprintln!("noa-code: Skipping agent MCP server {name}: {reason}");
            } else {
                let mut inline = Definition::new(config.clone(), "agent", false)
                    .expect("agent MCP server does not have an SDK host");
                inline.declaration = match (profile.explicit, profile.workspace) {
                    (true, _) => Declaration::InlineAgent,
                    (false, Some(root)) => Declaration::Directory(root.to_owned()),
                    (false, None) => Declaration::Default,
                };
                self.definitions.insert(name.clone(), inline);
            }
        }
    }

    pub(crate) fn with_discovery_cache(
        mut self,
        settings: &Settings,
        profile: Option<&Path>,
    ) -> Self {
        self.cache = cache::Store::configured(settings, profile);
        self
    }

    pub fn add_plugins(&mut self, plugins: &[LocalPlugin], cwd: &Path) {
        self.add_plugins_for_project(plugins, noa_code_tools::project_root(cwd), false);
    }

    pub(crate) fn add_eval_plugin(&mut self, plugin: LocalPlugin, project: &Path) {
        self.add_plugins_for_project(&[plugin], project, true);
    }

    fn add_plugins_for_project(
        &mut self,
        plugins: &[LocalPlugin],
        project: &Path,
        isolate_provider_environment: bool,
    ) {
        for plugin in plugins {
            for (server, value) in plugin.mcp_servers_in_order() {
                let name = format!("plugin_{}_{server}", plugin.name());
                if !server_name(server) || !server_name(&name) {
                    eprintln!(
                        "noa-code: Invalid MCP server name in plugin {}",
                        plugin.name()
                    );
                    continue;
                }
                if self.definitions.contains_key(&name) {
                    continue;
                }
                let label = format!("plugin:{}:{server}", plugin.name());
                if self.disabled.remove(&label) {
                    self.disabled.insert(name.clone());
                }
                self.plugin_order.push(name.clone());
                self.definitions.insert(
                    name,
                    Definition {
                        value: value.clone(),
                        source: "plugin",
                        managed: false,
                        sdk_tools: None,
                        startup_plugin: false,
                        declaration: Declaration::Default,
                        scope_conflict: None,
                        plugin: Some(PluginServer {
                            id: plugin.id().map(str::to_owned),
                            official_channel_source: crate::plugins::official_channel_marketplace(
                                plugin,
                            ),
                            label,
                            root: plugin.root().to_owned(),
                            project: project.to_owned(),
                            project_adopted: plugin.is_project_skill_plugin(),
                            isolate_provider_environment,
                            user_config: plugin.user_config_strings(),
                        }),
                    },
                );
            }
        }
    }

    pub fn load(
        cwd: &Path,
        config_home: Option<&Path>,
        sources: InstructionSources,
        rules: &PermissionRules,
        explicit: ExplicitServers,
        strict: bool,
    ) -> Result<Self, String> {
        let preferences = ProjectPreferences::for_directory(cwd, config_home);
        let global = preferences
            .as_ref()
            .and_then(|preferences| optional_config(&preferences.path, None));
        let project = preferences
            .as_ref()
            .and_then(|preferences| preferences.project.to_str())
            .and_then(|project| global.as_ref()?["projects"].get(project));
        let disabled = project
            .and_then(|project| project["disabledMcpServers"].as_array())
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let mut catalog = Self {
            preferences,
            config_home: config_home.map(Path::to_owned),
            disabled,
            ..Self::default()
        };
        let mut shadowed = BTreeMap::new();
        if !strict
            && sources.project
            && let Some(choices) = project.and_then(Value::as_object)
        {
            catalog.project_choices.add(choices, true);
        }
        if !strict
            && sources.user
            && let Some(global) = &global
        {
            catalog.add(global.get("mcpServers"), "user", None, &mut shadowed)?;
        }
        if !strict && sources.project {
            for path in project_config_files(cwd).into_iter().rev() {
                if rules.permits_context_file(&path)
                    && let Some(config) = optional_config(&path, path.parent())
                {
                    catalog.add(
                        config.get("mcpServers"),
                        "project",
                        path.parent(),
                        &mut shadowed,
                    )?;
                }
            }
        }
        if !strict
            && sources.local
            && let Some(global) = &global
        {
            if let Some(legacy) = cwd.to_str().and_then(|cwd| global["projects"].get(cwd)) {
                catalog.add(legacy.get("mcpServers"), "local", Some(cwd), &mut shadowed)?;
            }
            let root = noa_code_tools::project_root(cwd);
            if root != cwd
                && let Some(project) = project
            {
                catalog.add(
                    project.get("mcpServers"),
                    "local",
                    Some(root),
                    &mut shadowed,
                )?;
            }
        }
        for (name, scopes) in shadowed {
            let definition = catalog
                .definitions
                .get_mut(&name)
                .expect("shadowing MCP definition");
            definition.scope_conflict = definition.describe_scope_conflict(&scopes);
        }
        catalog.definitions.extend(explicit.definitions);
        catalog.reserved.extend(explicit.reserved);
        Ok(catalog)
    }

    pub(crate) fn add_managed(&mut self, servers: Map<String, Value>) {
        for (name, value) in servers {
            if reserved_server_name(&name) || !server_name(&name) {
                eprintln!("noa-code: Ignoring managed MCP server {name:?}: invalid server name");
                continue;
            }
            match Definition::new(value, "managed", false) {
                Ok(definition) => {
                    self.definitions.insert(name, definition);
                }
                Err(error) => eprintln!("noa-code: Ignoring managed MCP server {name:?}: {error}"),
            }
        }
    }

    fn add(
        &mut self,
        definitions: Option<&Value>,
        source: &'static str,
        declared_at: Option<&Path>,
        shadowed: &mut ShadowedServers,
    ) -> Result<(), String> {
        let Some(definitions) = definitions else {
            return Ok(());
        };
        let definitions = definitions
            .as_object()
            .ok_or("MCP servers must be a JSON object")?;
        for (name, definition) in
            read_definitions(definitions, source, declared_at, &mut self.reserved)?
        {
            if let Some(previous) = self.definitions.insert(name.clone(), definition)
                && previous.source != source
            {
                shadowed
                    .entry(name)
                    .or_default()
                    .insert(previous.source, previous);
            }
        }
        Ok(())
    }

    pub async fn connect(
        self,
        cwd: &Path,
        rules: &Arc<PermissionRules>,
        mode: PermissionMode,
        selection: &Selection,
        approvals: &ServerSettings,
        approval: (Approval, Approval),
    ) -> Connections {
        let (connections, startup) = self.start(cwd, rules, mode, selection, approvals, approval);
        startup.join_all().await;
        connections
    }

    pub fn start(
        self,
        cwd: &Path,
        rules: &Arc<PermissionRules>,
        mode: PermissionMode,
        selection: &Selection,
        approvals: &ServerSettings,
        (approve_project, approve_tool): (Approval, Approval),
    ) -> (Connections, JoinSet<()>) {
        let policy = Arc::new(ConnectionPolicy {
            cwd: cwd.to_owned(),
            preferences: self.preferences,
            config_home: self.config_home,
            rules: rules.clone(),
            mode,
            selection: selection.clone(),
            approve: approve_tool,
            approve_project,
            project_approval_dialog: self.project_approval_dialog,
            admission: approvals.admission.clone(),
            local_slots: Semaphore::new(
                self.local_batch_size
                    .unwrap_or(DEFAULT_LOCAL_CONNECTION_BATCH_SIZE),
            ),
            remote_slots: Semaphore::new(
                self.remote_batch_size
                    .unwrap_or(DEFAULT_REMOTE_CONNECTION_BATCH_SIZE),
            ),
            allowlist_stdio_env: self.allowlist_stdio_env,
            max_description_chars: self.max_description_chars,
            sdk_no_prefix: self.sdk_no_prefix,
            sdk_host: self.sdk_host,
            elicitation_hooks: self.elicitation_hooks,
            elicitation_terminal: self.elicitation_terminal,
            interactive_list_updates: self.interactive_list_updates,
            skill_approval_files: self.mcp_skills.filter(|_| !approvals.skills_disabled),
            skill_revocations: Arc::default(),
            cancel_unanswered_elicitation: self.cancel_unanswered_elicitation,
            cache: self.cache,
            profile_access: self.profile_access,
            profile_connections: Mutex::default(),
            channels: self.channels,
            session_id: self.session_id,
            #[cfg(test)]
            test_connector: self.test_connector,
        });
        let connections = Connections {
            peers: None,
            policy: Some(policy.clone()),
            profile_references: None,
            changes: Arc::default(),
            held_skills: mcp::HeldSkills::default(),
            reserved: Arc::new(self.reserved),
            inventory: Arc::new(RwLock::new(Inventory {
                entries: BTreeMap::new(),
                disabled: self.disabled,
            })),
        };
        let startup = start_servers(
            self.definitions,
            self.plugin_order,
            &self.project_choices,
            &policy,
            &connections,
            approvals,
        );
        (connections, startup)
    }
}

fn start_servers(
    mut definitions: BTreeMap<String, Definition>,
    plugin_order: Vec<String>,
    project_choices: &ProjectChoices,
    policy: &Arc<ConnectionPolicy>,
    connections: &Connections,
    approvals: &ServerSettings,
) -> JoinSet<()> {
    let mut startup = JoinSet::new();
    let plugins = take_plugin_definitions(&mut definitions, plugin_order);
    let mut configured_endpoints = BTreeSet::new();
    for (name, mut definition) in definitions.into_iter().chain(plugins) {
        if !definition.sdk() && !definition.admitted_by(&name, &policy.admission) {
            continue;
        }
        let endpoint = definition.connection_endpoint();
        if definition.plugin.is_some()
            && endpoint
                .as_ref()
                .is_some_and(|endpoint| configured_endpoints.contains(endpoint))
        {
            continue;
        }
        let disabled = connections
            .inventory
            .read()
            .expect("MCP servers")
            .disabled
            .contains(&name);
        definition.startup_plugin = definition.plugin.is_some();
        let definition = Arc::new(definition);
        let saved_choice = (definition.source == "project")
            .then(|| project_choices.choice(&name))
            .flatten();
        let project_block = match definition.project_block(&name, approvals, saved_choice) {
            Some(ProjectBlock::Approval) if !disabled => {
                policy.request_project_approval(&name, &definition)
            }
            block => block,
        };
        if !disabled
            && project_block.is_none()
            && let Some(endpoint) = endpoint
        {
            configured_endpoints.insert(endpoint);
        }
        let entry = if disabled || project_block.is_some() {
            Arc::new(ServerEntry::disabled(definition, project_block))
        } else if definition.url_placeholder() || definition.sdk() && policy.sdk_host.is_some() {
            Arc::new(ServerEntry::unavailable(definition, "pending", None))
        } else if let Some(hit) = policy.cached(&name, &definition) {
            let refresh = hit.refresh;
            let cached = Arc::new(ServerEntry::from_cache(definition, Arc::new(hit), policy));
            connections.insert(name.clone(), cached.clone());
            if refresh {
                connections.start_cached(&name, &cached.definition, true);
            }
            continue;
        } else {
            let (entry, attempt) = connections.connecting(&name, definition, true);
            connections.insert(name, entry);
            startup.spawn(async move {
                let _ = attempt.finish().await;
            });
            continue;
        };
        connections.insert(name, entry);
    }
    startup
}
