use std::collections::BTreeMap;
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, RwLock, Weak};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{Mutex, mpsc, oneshot, watch};

use super::connection::ConnectionInstructions;
use super::discovery::{Discovery, DiscoveryError, SessionDiscovery};
use super::inventory::{DiscoveredTool, ToolInventory};
use super::notifications::ListKind;
use super::prompts::PromptDefinition;
use super::{
    AuthenticationAction, AuthenticationError, Connection, Connector, ElicitationHandler,
    InventoryVersions, MODERN_PROTOCOL, McpTool, Prompt, ReconnectMode, RecoveryStatus, RpcError,
    SkillPublicationObserver, WorkspaceRoots, resources, skills, timeout, transient_disconnect,
};
use crate::{Approval, PermissionMode, PermissionRules};

pub(super) struct Server {
    pub(super) name: String,
    pub(super) connector: Box<dyn Connector>,
    pub(super) elicitation: Option<Arc<dyn ElicitationHandler>>,
    pub(super) roots: Option<WorkspaceRoots>,
    pub(super) tool_timeout: Option<u64>,
    pub(super) connection: Mutex<Option<Connection>>,
    pub(super) request_gate: tokio::sync::RwLock<()>,
    pub(super) closed: watch::Sender<bool>,
    pub(super) needs_authentication: AtomicBool,
    pub(super) recovery: RwLock<Option<RecoveryStatus>>,
    pub(super) interactive: bool,
    pub(super) info: RwLock<Option<Value>>,
    pub(super) instructions: RwLock<Weak<ConnectionInstructions>>,
    pub(super) hook_window: HookWindow,
    pub(super) tools: RwLock<ToolInventory<Arc<DiscoveredTool>>>,
    pub(super) prompts: RwLock<Result<Vec<Arc<PromptDefinition>>, String>>,
    pub(super) resources: RwLock<Option<resources::ResourceEntries>>,
    pub(super) skills: RwLock<skills::SkillEntries>,
    pub(super) supports_skills: AtomicBool,
    pub(super) observe_skills: Option<SkillPublicationObserver>,
    pub(super) skill_publication: Mutex<()>,
    pub(super) requested_updates: u8,
    pub(super) list_changes: watch::Sender<InventoryVersions>,
    pub(super) inventory_updates: watch::Sender<InventoryVersions>,
}

pub(super) type HookWindow = watch::Sender<Option<mpsc::Sender<HookRequest>>>;

pub(super) struct HookRequest {
    pub(super) method: String,
    pub(super) params: Value,
    pub(super) tool: Option<Arc<DiscoveredTool>>,
    pub(super) idle: Option<Duration>,
    pub(super) response_limit: Option<usize>,
    pub(super) reply: oneshot::Sender<io::Result<Result<Value, RpcError>>>,
}

pub(super) struct OpenHookWindow(pub(super) HookWindow);

impl OpenHookWindow {
    pub(super) fn close(&self, requests: &mut mpsc::Receiver<HookRequest>) {
        requests.close();
        self.0.send_replace(None);
    }
}

impl Drop for OpenHookWindow {
    fn drop(&mut self) {
        self.0.send_replace(None);
    }
}

impl Server {
    pub(super) fn task_identity(&self) -> Option<u64> {
        let mut identity = DefaultHasher::new();
        (
            MODERN_PROTOCOL,
            self.connector.task_identity()?,
            self.tool_timeout,
        )
            .hash(&mut identity);
        Some(identity.finish())
    }

    pub(super) fn prompt(self: &Arc<Self>, definition: &Arc<PromptDefinition>) -> Prompt {
        Prompt {
            name: definition.name.clone(),
            description: definition.description.clone(),
            definition: definition.clone(),
            server: self.clone(),
        }
    }

    pub(super) fn callable(
        self: &Arc<Self>,
        tool: &Arc<DiscoveredTool>,
        rules: &Arc<PermissionRules>,
        mode: PermissionMode,
        approve: Approval,
    ) -> McpTool {
        McpTool {
            tool: tool.clone(),
            server: self.clone(),
            rules: rules.clone(),
            mode,
            approve,
        }
    }

    pub(super) fn has_tool(&self, tool: &Arc<DiscoveredTool>) -> bool {
        self.tools
            .read()
            .expect("MCP tool inventory")
            .entries
            .iter()
            .any(|current| Arc::ptr_eq(current, tool))
    }

    pub(super) async fn watch_inventory(
        server: Weak<Self>,
        mut changes: watch::Receiver<InventoryVersions>,
    ) {
        let mut previous = InventoryVersions::default();
        while changes.changed().await.is_ok() {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let current = *changes.borrow_and_update();
            let Some(active) = server.upgrade() else {
                break;
            };
            if active.closed() {
                return;
            }
            active.check_transport().await;
            if active
                .recovery
                .read()
                .expect("MCP recovery status")
                .as_ref()
                .is_some_and(|status| status.state == "pending")
            {
                drop(active);
                Self::recover(&server).await;
                previous = current;
                continue;
            }
            for kind in ListKind::ALL {
                if active.closed() {
                    return;
                }
                if current.changed_since(previous, kind) {
                    let _ = active.until_connected(active.refresh_list(kind)).await;
                }
            }
            previous = current;
        }
    }

    pub(super) async fn watch_roots(
        server: Weak<Self>,
        mut changes: watch::Receiver<()>,
        mut closed: watch::Receiver<bool>,
    ) {
        changes.mark_changed();
        loop {
            tokio::select! {
                biased;
                _ = closed.wait_for(|closed| *closed) => return,
                changed = changes.changed() => {
                    if changed.is_err() { return; }
                }
            }
            let Some(server) = server.upgrade() else {
                return;
            };
            let _: io::Result<()> = server
                .until_connected(async {
                    let _exclusive = server.request_gate.write().await;
                    let mut current = server.connection.lock().await;
                    if let Some(connection) = current.as_mut()
                        && let Err(error) = connection.notify_roots_changed().await
                        && (transient_disconnect(&error)
                            || AuthenticationError::from_io(&error).is_some())
                    {
                        current.take();
                        server.connection_error(&error);
                    }
                    Ok(())
                })
                .await;
        }
    }

    pub(super) fn online(&self) -> bool {
        !self.closed() && self.recovery.read().expect("MCP recovery status").is_none()
    }

    fn set_recovery(&self, status: Option<RecoveryStatus>) {
        *self.recovery.write().expect("MCP recovery status") = status;
        self.inventory_updates.send_modify(|_| {});
    }

    pub(super) fn connection_error(&self, error: &io::Error) {
        if !self.online() {
            return;
        }
        let state = match self.connector.reconnect_mode() {
            ReconnectMode::Manual => return,
            ReconnectMode::Stdio => {
                if !self.interactive
                    || !matches!(
                        error.kind(),
                        io::ErrorKind::UnexpectedEof
                            | io::ErrorKind::BrokenPipe
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::NotConnected
                    )
                {
                    return;
                }
                "failed"
            }
            _ if AuthenticationError::from_io(error).is_some() => "needs-auth",
            _ if transient_disconnect(error) => "pending",
            _ => return,
        };
        self.set_recovery(Some(RecoveryStatus {
            state,
            detail: error.to_string(),
        }));
        if state == "pending" {
            self.list_changes.send_modify(|_| {});
        }
    }

    async fn check_transport(&self) {
        if self.connector.reconnect_mode() == ReconnectMode::Manual || !self.online() {
            return;
        }
        let _exclusive = self.request_gate.write().await;
        let mut slot = self.connection.lock().await;
        self.discard_disconnected(&mut slot);
    }

    pub(super) fn discard_disconnected(&self, slot: &mut Option<Connection>) {
        if slot.as_ref().is_some_and(|connection| {
            connection
                .notifications
                .disconnected
                .load(AtomicOrdering::Relaxed)
        }) {
            slot.take();
            self.connection_error(&io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "MCP connection closed",
            ));
        }
    }

    async fn recover(server: &Weak<Self>) {
        let Some(active) = server.upgrade() else {
            return;
        };
        let mut closed = active.closed.subscribe();
        let mode = active.connector.reconnect_mode();
        let interactive = active.interactive;
        drop(active);
        let limit = Duration::from_secs(if interactive { 86_400 } else { 1_800 });
        let deadline = tokio::time::Instant::now() + limit;
        let mut attempts = 0;
        loop {
            let delay = if attempts < 5 {
                Duration::from_secs(1 << attempts)
            } else {
                Duration::from_secs(60)
            };
            tokio::select! {
                _ = closed.wait_for(|closed| *closed) => return,
                _ = tokio::time::sleep(delay) => {}
            }
            let Some(active) = server.upgrade() else {
                return;
            };
            let Err(failure) = active.until_connected(active.reopen()).await else {
                return;
            };
            if active.closed() {
                return;
            }
            attempts += 1;
            let (error, connection_failure) = match failure {
                DiscoveryError::Connect(error) => (error, true),
                DiscoveryError::List(error) => (error, false),
            };
            let auth = AuthenticationError::from_io(&error);
            let transient = connection_failure
                && (transient_disconnect(&error)
                    || (active.connector.can_refresh_initial_authentication()
                        && auth.is_some_and(|error| {
                            error.action == AuthenticationAction::HelperRejected
                                || error.action == AuthenticationAction::RefreshOAuth
                                    && attempts == 1
                        })));
            let extend = mode == ReconnectMode::Http
                && transient
                && tokio::time::Instant::now() + Duration::from_secs(60) < deadline;
            let state = if attempts < 5 && transient {
                "pending"
            } else if extend {
                if interactive { "retrying" } else { "failed" }
            } else if auth.is_some() {
                "needs-auth"
            } else {
                "failed"
            };
            active.set_recovery(Some(RecoveryStatus {
                state,
                detail: error.to_string(),
            }));
            if !transient || (!extend && attempts >= 5) {
                return;
            }
        }
    }

    async fn reopen(&self) -> Result<(), DiscoveryError> {
        let SessionDiscovery {
            connection,
            info,
            tools,
            prompts,
            resources,
            skills,
        } = SessionDiscovery::open(
            &self.name,
            Discovery {
                connector: self.connector.as_ref(),
                elicitation: self.elicitation.as_ref(),
                roots: self.roots.as_ref(),
                list_changes: &self.list_changes,
                requested_updates: self.requested_updates,
                discover_skills: self.observe_skills.is_some(),
            },
            false,
        )
        .await?;
        let mut connection = connection
            .filter(|connection| {
                !connection
                    .notifications
                    .disconnected
                    .load(AtomicOrdering::Relaxed)
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "MCP connection closed during discovery",
                )
            })?;
        connection.hook_window = Some(self.hook_window.clone());
        let _publication = self.skill_publication.lock().await;
        let previous = self
            .skills
            .read()
            .expect("MCP skill inventory")
            .as_ref()
            .cloned()
            .unwrap_or_default();
        let skills =
            skills::publish(&self.name, skills, &previous, self.observe_skills.as_ref()).await;
        let _exclusive = self.request_gate.write().await;
        let mut current = self.connection.lock().await;
        connection.notify_roots_changed().await?;
        self.replace_tools(tools);
        let mut old_prompts = self.prompts.write().expect("MCP prompt inventory");
        if prompts.is_ok() || old_prompts.is_err() {
            *old_prompts = prompts;
        }
        let mut old_resources = self.resources.write().expect("MCP resource inventory");
        if !resources.as_ref().is_some_and(Result::is_err)
            || !old_resources.as_ref().is_some_and(Result::is_ok)
        {
            *old_resources = resources;
        }
        *self.info.write().expect("MCP server information") = info;
        *self.skills.write().expect("MCP skill inventory") = skills;
        self.remember_connection(&connection);
        *current = Some(connection);
        self.needs_authentication
            .store(false, AtomicOrdering::Relaxed);
        self.set_recovery(None);
        self.inventory_updates.send_modify(|versions| {
            for kind in ListKind::ALL {
                versions.advance(kind);
            }
        });
        Ok(())
    }

    async fn refresh_list(&self, kind: ListKind) -> io::Result<()> {
        let _exclusive = self.request_gate.write().await;
        let mut current = self.connection.lock().await;
        let Some(connection) = current.as_mut() else {
            return Ok(());
        };
        let refreshed = tokio::time::timeout(timeout("MCP_TIMEOUT", 30_000), async {
            let changed = match kind {
                ListKind::Tools => self.replace_tools(
                    connection
                        .tools(&self.name, self.connector.omit_tool_prefix())
                        .await?,
                ),
                ListKind::Prompts => {
                    let prompts = connection.prompts().await?;
                    let mut previous = self.prompts.write().expect("MCP prompt inventory");
                    if previous
                        .as_ref()
                        .is_ok_and(|current| current.iter().map(Arc::as_ref).eq(&prompts))
                    {
                        return Ok(());
                    }
                    *previous = Ok(prompts.into_iter().map(Arc::new).collect());
                    true
                }
                ListKind::Resources => {
                    let entries = resources::list(connection).await?;
                    let mut previous = self.resources.write().expect("MCP resource inventory");
                    if previous.as_ref().is_some_and(|current| {
                        current.as_deref().is_ok_and(|current| current == entries)
                    }) {
                        return Ok(());
                    }
                    *previous = Some(Ok(entries.into()));
                    true
                }
            };
            if changed {
                self.inventory_updates
                    .send_modify(|versions| versions.advance(kind));
            }
            Ok(())
        })
        .await;
        match refreshed {
            Ok(result) => {
                if let Err(error) = &result
                    && (transient_disconnect(error)
                        || AuthenticationError::from_io(error).is_some())
                {
                    current.take();
                    self.connection_error(error);
                }
                result
            }
            Err(_) => {
                current.take();
                let error = io::Error::new(io::ErrorKind::TimedOut, "MCP list refresh timed out");
                self.connection_error(&error);
                Err(error)
            }
        }
    }

    pub(super) fn replace_tools(&self, tools: ToolInventory<DiscoveredTool>) -> bool {
        let mut previous = self.tools.write().expect("MCP tool inventory");
        let changed = !previous.entries.iter().map(Arc::as_ref).eq(&tools.entries);
        let omissions_changed = previous.omissions != tools.omissions;
        if changed {
            let by_name: BTreeMap<_, _> = previous
                .entries
                .iter()
                .map(|tool| (tool.spec.name.as_str(), tool))
                .collect();
            previous.entries = tools
                .entries
                .into_iter()
                .map(|tool| match by_name.get(tool.spec.name.as_str()) {
                    Some(previous) if previous.as_ref() == &tool => (*previous).clone(),
                    _ => Arc::new(tool),
                })
                .collect();
        }
        previous.omissions = tools.omissions;
        changed || omissions_changed
    }

    pub(super) async fn initialize(&self) -> io::Result<Connection> {
        let mut connection = Connection::initialize(
            self.connector.as_ref(),
            self.elicitation.as_ref(),
            self.roots.as_ref(),
            &self.list_changes,
            self.requested_updates,
        )
        .await?;
        connection.hook_window = Some(self.hook_window.clone());
        Ok(connection)
    }

    pub(super) fn remember_connection(&self, connection: &Connection) {
        self.supports_skills
            .store(connection.supports_skills, AtomicOrdering::Relaxed);
        *self.instructions.write().expect("MCP server instructions") =
            connection.instructions_ref();
    }

    pub(super) fn closed(&self) -> bool {
        *self.closed.borrow()
    }

    pub(super) async fn until_connected<T, E: From<io::Error>>(
        &self,
        work: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        let mut closed = self.closed.subscribe();
        tokio::select! {
            biased;
            _ = closed.wait_for(|closed| *closed) => Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "MCP server disconnected",
            ).into()),
            result = work => result,
        }
    }
}
