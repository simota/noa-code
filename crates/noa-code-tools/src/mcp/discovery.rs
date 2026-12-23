use std::io;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, RwLock, Weak};
use std::time::Duration;

use noa_code_core::Tool;
use serde_json::Value;
use tokio::sync::{Mutex, watch};

use super::inventory::{DiscoveredTool, ToolInventory};
use super::notifications::ListKind;
use super::prompts::PromptDefinition;
use super::{
    AuthenticationAction, AuthenticationError, Connection, ConnectionControl, Connector,
    ElicitationHandler, ExpiredHttpSession, HttpStatusError, InventoryVersions, IoFuture, McpTool,
    ReconnectMode, Server, SkillPublicationObserver, WorkspaceRoots, resources, skills, timeout,
    transient_disconnect,
};
use crate::{Approval, PermissionMode, PermissionRules, permissions::Access};

pub struct Discovered {
    server: Arc<Server>,
    pub info: Option<Value>,
    pub(super) tools: Vec<Arc<DiscoveredTool>>,
}

pub(super) struct SessionDiscovery {
    pub(super) connection: Option<Connection>,
    pub(super) tools: ToolInventory<DiscoveredTool>,
    pub(super) prompts: Result<Vec<Arc<PromptDefinition>>, String>,
    pub(super) resources: Option<resources::ResourceEntries>,
    pub(super) skills: skills::SkillEntries,
    pub(super) info: Option<Value>,
}

pub(super) struct Discovery<'a> {
    pub(super) connector: &'a dyn Connector,
    pub(super) elicitation: Option<&'a Arc<dyn ElicitationHandler>>,
    pub(super) roots: Option<&'a WorkspaceRoots>,
    pub(super) list_changes: &'a watch::Sender<InventoryVersions>,
    pub(super) requested_updates: u8,
    pub(super) discover_skills: bool,
}

pub(super) enum DiscoveryError {
    Connect(io::Error),
    List(io::Error),
}

impl From<io::Error> for DiscoveryError {
    fn from(error: io::Error) -> Self {
        Self::Connect(error)
    }
}

impl Discovery<'_> {
    async fn connect(&self, first: bool) -> io::Result<Connection> {
        let mut retries = 0;
        loop {
            let connected = tokio::time::timeout(
                timeout("MCP_TIMEOUT", 30_000),
                Connection::initialize(
                    self.connector,
                    self.elicitation,
                    self.roots,
                    self.list_changes,
                    self.requested_updates,
                ),
            )
            .await
            .unwrap_or_else(|_| {
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "MCP connection timed out",
                ))
            });
            match connected {
                Err(error)
                    if first
                        && self.connector.reconnect_mode() == ReconnectMode::Http
                        && retries < 3
                        && (transient_disconnect(&error)
                            || (self.connector.can_refresh_initial_authentication()
                                && AuthenticationError::from_io(&error).is_some_and(|auth| {
                                    auth.action == AuthenticationAction::HelperRejected
                                        || auth.action == AuthenticationAction::RefreshOAuth
                                            && retries == 0
                                }))) =>
                {
                    tokio::time::sleep(Duration::from_secs(1 << retries)).await;
                    retries += 1;
                }
                connected => return connected,
            }
        }
    }

    async fn list<T>(
        &self,
        slot: &mut Option<Connection>,
        timed_out: &'static str,
        fetch: impl for<'c> Fn(&'c mut Connection) -> IoFuture<'c, T>,
    ) -> io::Result<T> {
        let mut retries = 0;
        loop {
            let result = async {
                if slot.is_none() {
                    *slot = Some(self.connect(false).await?);
                }
                let connection = slot.as_mut().expect("initialized MCP connection");
                tokio::time::timeout(timeout("MCP_TIMEOUT", 30_000), fetch(connection))
                    .await
                    .unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, timed_out)))
            }
            .await;
            let Err(error) = &result else {
                return result;
            };
            if retries >= 3 || !transient_list_error(error) {
                return result;
            }
            let in_place = slot.as_ref().is_some_and(|connection| {
                !connection
                    .notifications
                    .disconnected
                    .load(AtomicOrdering::Relaxed)
                    && connection.transport.retry_discovery_in_place(error)
            });
            if !in_place {
                if !matches!(
                    self.connector.reconnect_mode(),
                    ReconnectMode::Http | ReconnectMode::WebSocket
                ) {
                    return result;
                }
                slot.take();
            }
            tokio::time::sleep(Duration::from_millis(100 << retries)).await;
            retries += 1;
        }
    }
}

fn transient_list_error(error: &io::Error) -> bool {
    if let Some(cause) = error.get_ref() {
        if let Some(status) = cause.downcast_ref::<HttpStatusError>() {
            return (500..600).contains(&status.0);
        }
        if cause.is::<ExpiredHttpSession>() || cause.is::<AuthenticationError>() {
            return false;
        }
    }
    error.kind() != io::ErrorKind::TimedOut && transient_disconnect(error)
}

impl SessionDiscovery {
    pub(super) async fn open(
        name: &str,
        discovery: Discovery<'_>,
        first: bool,
    ) -> Result<Self, DiscoveryError> {
        let mut connection = Some(discovery.connect(first).await?);
        let omit_prefix = discovery.connector.omit_tool_prefix();
        let tools = discovery
            .list(&mut connection, "MCP discovery timed out", |connection| {
                let name = name.to_owned();
                Box::pin(async move { connection.tools(&name, omit_prefix).await })
            })
            .await
            .map_err(DiscoveryError::List)?;
        let connected = connection.as_mut().expect("initialized MCP connection");
        let info = connected.info.take();
        let supports_prompts = connected.supports_prompts && !discovery.connector.tools_only();
        let supports_resources = connected.supports_resources && !discovery.connector.tools_only();
        let prompts = if supports_prompts && name != "anthropic-skills" {
            let result = discovery
                .list(
                    &mut connection,
                    "MCP prompt discovery timed out",
                    |connection| Box::pin(connection.prompts()),
                )
                .await;
            if let Err(error) = &result
                && connection.as_ref().is_some_and(|connection| {
                    !connection.list_connection_usable(ListKind::Prompts, error)
                })
            {
                connection = None;
            }
            result
        } else {
            Ok(Vec::new())
        };
        let resources = if supports_resources {
            Some(
                discovery
                    .list(
                        &mut connection,
                        "MCP resource discovery timed out",
                        |connection| Box::pin(resources::list(connection)),
                    )
                    .await,
            )
        } else {
            None
        };
        if let Some(Err(error)) = &resources
            && connection.as_ref().is_none_or(|connection| {
                !connection.list_connection_usable(ListKind::Resources, error)
            })
        {
            connection = None;
        }
        let skills = if discovery.discover_skills
            && connection
                .as_ref()
                .is_some_and(|connection| connection.supports_skills)
            && !discovery.connector.tools_only()
        {
            discovery
                .list(
                    &mut connection,
                    "MCP skill discovery timed out",
                    |connection| Box::pin(skills::list(connection)),
                )
                .await
                .map_err(|error| error.to_string())
        } else {
            Ok(Vec::new())
        };
        Ok(Self {
            connection,
            tools,
            prompts: prompts
                .map(|prompts| prompts.into_iter().map(Arc::new).collect())
                .map_err(|error| error.to_string()),
            resources: resources
                .map(|entries| entries.map(Arc::from).map_err(|error| error.to_string())),
            skills,
            info,
        })
    }
}

impl Discovered {
    pub async fn open(
        name: &str,
        connector: Box<dyn Connector>,
        tool_timeout: Option<u64>,
    ) -> io::Result<Self> {
        Self::open_session(name, connector, tool_timeout, None, false).await
    }

    pub async fn open_session(
        name: &str,
        connector: Box<dyn Connector>,
        tool_timeout: Option<u64>,
        elicitation: Option<Arc<dyn ElicitationHandler>>,
        refresh_prompt_resources: bool,
    ) -> io::Result<Self> {
        Self::open_session_with_roots(
            name,
            connector,
            tool_timeout,
            elicitation,
            refresh_prompt_resources,
            None,
        )
        .await
    }

    pub async fn open_session_with_roots(
        name: &str,
        connector: Box<dyn Connector>,
        tool_timeout: Option<u64>,
        elicitation: Option<Arc<dyn ElicitationHandler>>,
        refresh_prompt_resources: bool,
        roots: Option<WorkspaceRoots>,
    ) -> io::Result<Self> {
        Self::open_session_with_skills(
            name,
            connector,
            tool_timeout,
            elicitation,
            refresh_prompt_resources,
            roots,
            None,
        )
        .await
    }

    pub async fn open_session_with_skills(
        name: &str,
        connector: Box<dyn Connector>,
        tool_timeout: Option<u64>,
        elicitation: Option<Arc<dyn ElicitationHandler>>,
        refresh_prompt_resources: bool,
        roots: Option<WorkspaceRoots>,
        observe_skills: Option<SkillPublicationObserver>,
    ) -> io::Result<Self> {
        let mut requested_updates = ListKind::Tools.bit();
        if refresh_prompt_resources && !connector.tools_only() {
            requested_updates |= ListKind::Resources.bit();
            if name != "anthropic-skills" {
                requested_updates |= ListKind::Prompts.bit();
            }
        }
        let (list_changes, changes) = watch::channel(InventoryVersions::default());
        let roots_changes = roots.as_ref().map(WorkspaceRoots::changes);
        let SessionDiscovery {
            mut connection,
            tools,
            prompts,
            resources,
            skills,
            info,
        } = SessionDiscovery::open(
            name,
            Discovery {
                connector: connector.as_ref(),
                elicitation: elicitation.as_ref(),
                roots: roots.as_ref(),
                list_changes: &list_changes,
                requested_updates,
                discover_skills: observe_skills.is_some(),
            },
            true,
        )
        .await
        .map_err(|error| match error {
            DiscoveryError::Connect(error) | DiscoveryError::List(error) => error,
        })?;
        let hook_window = watch::Sender::new(None);
        if let Some(connection) = &mut connection {
            connection.hook_window = Some(hook_window.clone());
        }
        let tools = tools.map_entries(Arc::new);
        let initial_tools = tools.entries.clone();
        let skills = skills::publish(name, skills, &[], observe_skills.as_ref()).await;
        let supports_skills = connection
            .as_ref()
            .is_some_and(|active| active.supports_skills);
        let instructions = connection
            .as_ref()
            .map_or_else(Weak::new, Connection::instructions_ref);
        let server = Arc::new(Server {
            name: name.to_owned(),
            connector,
            elicitation,
            roots,
            tool_timeout,
            connection: Mutex::new(connection),
            request_gate: tokio::sync::RwLock::new(()),
            closed: watch::Sender::new(false),
            needs_authentication: AtomicBool::new(false),
            recovery: RwLock::new(None),
            interactive: refresh_prompt_resources,
            info: RwLock::new(info.clone()),
            instructions: RwLock::new(instructions),
            hook_window,
            tools: RwLock::new(tools),
            prompts: RwLock::new(prompts),
            resources: RwLock::new(resources),
            skills: RwLock::new(skills),
            supports_skills: AtomicBool::new(supports_skills),
            observe_skills,
            skill_publication: Mutex::default(),
            requested_updates,
            list_changes,
            inventory_updates: watch::Sender::new(InventoryVersions::default()),
        });
        tokio::spawn(Server::watch_inventory(Arc::downgrade(&server), changes));
        if let Some(changes) = roots_changes {
            tokio::spawn(Server::watch_roots(
                Arc::downgrade(&server),
                changes,
                server.closed.subscribe(),
            ));
        }
        Ok(Self {
            server,
            info,
            tools: initial_tools,
        })
    }

    pub fn connection_control(&self) -> ConnectionControl {
        ConnectionControl(self.server.clone())
    }

    pub fn tool_status(&self, rules: &PermissionRules) -> impl Iterator<Item = (&str, &Value)> {
        self.tools
            .iter()
            .filter(|tool| rules.mcp_rule(&tool.spec.name) != Some(Access::Deny))
            .map(|tool| (tool.spec.name.as_str(), &tool.status))
    }

    pub fn into_tools(
        self,
        rules: &Arc<PermissionRules>,
        mode: PermissionMode,
        approve: Approval,
    ) -> Vec<Box<dyn Tool>> {
        self.into_callable_tools(rules, mode, approve)
            .into_iter()
            .filter(|tool| mode != PermissionMode::ReadOnly && tool.visible_to("model"))
            .map(|tool| Box::new(tool) as Box<dyn Tool>)
            .collect()
    }

    pub fn into_callable_tools(
        self,
        rules: &Arc<PermissionRules>,
        mode: PermissionMode,
        approve: Approval,
    ) -> Vec<McpTool> {
        self.tools
            .iter()
            .filter(|tool| rules.mcp_rule(&tool.spec.name) != Some(Access::Deny))
            .map(|tool| self.server.callable(tool, rules, mode, approve))
            .collect()
    }
}
