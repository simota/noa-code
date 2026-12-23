use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use noa_code_core::valid_mcp_name as valid_name;
use serde_json::{Value, json};
use tokio::sync::{Mutex, watch};

use super::inventory::{DiscoveredTool, ToolInventory, ToolOmission, tool_status, tool_visible_to};
use super::notifications::ListKind;
use super::prompts::PromptDefinition;
use super::server::HookWindow;
use super::{
    Connector, ElicitationHandler, ElicitationNotifications, FRAME_LIMIT, HttpStatusError,
    InventoryVersions, LIST_LIMIT, ListSubscription, MAX_SERVER_INSTRUCTIONS_BYTES,
    MODERN_PROTOCOL, PROTOCOLS, ReconnectMode, RpcError, SERVER_INFO_META, ServerNotifications,
    ToolHeaders, Transport, WorkspaceRoots, invalid, model_tool_spec, output, qualified_name,
    responses, rpc, skills, timeout,
};

pub(super) struct Connection {
    pub(super) transport: Box<dyn Transport>,
    pub(super) modern: bool,
    modern_list_updates: u8,
    pub(super) elicitation: Option<ElicitationNotifications>,
    pub(super) roots: Option<WorkspaceRoots>,
    last_roots: Option<Value>,
    pub(super) notifications: ServerNotifications,
    pub(super) info: Option<Value>,
    instructions: Option<Arc<ConnectionInstructions>>,
    pub(super) next_id: u64,
    parallel_ids: Arc<AtomicU64>,
    pub(super) forked: bool,
    pub(super) hook_turn: Arc<Mutex<()>>,
    supports_tools: bool,
    pub(super) supports_prompts: bool,
    pub(super) supports_resources: bool,
    pub(super) supports_skills: bool,
    pub(super) hook_window: Option<HookWindow>,
    pub(super) buffered_reply: Option<Value>,
    pub(super) abandoned_ids: BTreeSet<u64>,
}

pub(super) struct ConnectionInstructions {
    pub(super) text: Arc<str>,
    pub(super) channel: bool,
    pub(super) disconnected: Arc<AtomicBool>,
}

#[derive(Clone)]
pub(super) struct WireRequest<'a> {
    pub(super) method: &'a str,
    pub(super) params: Value,
    pub(super) schema: Option<&'a Value>,
    pub(super) tasks: bool,
    pub(super) task_deadline: Option<tokio::time::Instant>,
    pub(super) response_limit: Option<usize>,
    pub(super) parallel: bool,
}

impl<'a> WireRequest<'a> {
    pub(super) fn new(method: &'a str, params: Value, tool: Option<&'a DiscoveredTool>) -> Self {
        Self {
            method,
            params,
            schema: tool.map(|tool| &tool.wire_schema),
            tasks: false,
            task_deadline: None,
            response_limit: None,
            parallel: false,
        }
    }
}

impl Connection {
    pub(super) fn fork(&self) -> Option<Self> {
        Some(Self {
            transport: self.transport.fork()?,
            modern: self.modern,
            modern_list_updates: self.modern_list_updates,
            elicitation: self.elicitation.clone(),
            roots: self.roots.clone(),
            last_roots: self.last_roots.clone(),
            notifications: self.notifications.clone(),
            info: None,
            instructions: self.instructions.clone(),
            next_id: 0,
            parallel_ids: self.parallel_ids.clone(),
            forked: true,
            hook_turn: self.hook_turn.clone(),
            supports_tools: self.supports_tools,
            supports_prompts: self.supports_prompts,
            supports_resources: self.supports_resources,
            supports_skills: self.supports_skills,
            hook_window: self.hook_window.clone(),
            buffered_reply: None,
            abandoned_ids: BTreeSet::new(),
        })
    }

    pub(super) fn list_connection_usable(&self, kind: ListKind, error: &io::Error) -> bool {
        (self.notifications.supports_updates(kind) || self.modern_list_updates & kind.bit() != 0)
            && matches!(
                error.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::Other
            )
    }

    pub(super) async fn initialize(
        connector: &dyn Connector,
        elicitation: Option<&Arc<dyn ElicitationHandler>>,
        roots: Option<&WorkspaceRoots>,
        list_changes: &watch::Sender<InventoryVersions>,
        requested_updates: u8,
    ) -> io::Result<Self> {
        if connector.modern_protocol_probe() {
            let mut connection = Self::new(
                connector.open().await?,
                elicitation,
                roots,
                list_changes,
                true,
            );
            connection.transport.set_protocol(MODERN_PROTOCOL);
            if let Some(supported) = connection.probe(connector.reconnect_mode()).await? {
                let requested = supported & requested_updates;
                if requested != 0 {
                    let subscription = ListSubscription::new(
                        connection.next_request_id(),
                        requested,
                        connection.notifications.clone(),
                        connection.client_capabilities(),
                    );
                    connection.transport.subscribe_lists(subscription).await?;
                    connection.modern_list_updates = requested;
                }
                return Ok(connection);
            }
        }
        let mut connection = Self::new(
            connector.open().await?,
            elicitation,
            roots,
            list_changes,
            false,
        );
        let capabilities = connection.client_capabilities();
        let reply = rpc(connection
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOLS[0],
                    "capabilities": capabilities,
                    "clientInfo": {"name":"noa-code","version":env!("CARGO_PKG_VERSION")},
                }),
            )
            .await?)?;
        let version = PROTOCOLS
            .iter()
            .copied()
            .find(|version| reply["protocolVersion"] == *version)
            .filter(|_| reply["capabilities"].is_object())
            .ok_or_else(|| invalid("invalid or unsupported MCP initialization response"))?;
        connection.transport.set_protocol(version);
        connection.read_capabilities(&reply["capabilities"], &reply["serverInfo"]);
        if reply["capabilities"]["experimental"]["claude/channel"].is_object()
            && let Some(mut channel) = connector.channel_listener()
        {
            if reply["capabilities"]["experimental"]["claude/channel/permission"].is_object()
                && let Some(sender) = connection.notifications.channel_sender.get()
            {
                channel = channel.bind_permission_sink(sender.clone());
            }
            let _ = connection.notifications.channel.set(channel);
        }
        connection.read_instructions(&reply["instructions"]);
        let supported = ListKind::supported(&reply["capabilities"]);
        connection
            .notifications
            .list_changed
            .store(supported & requested_updates, AtomicOrdering::Relaxed);
        connection
            .transport
            .send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await?;
        Ok(connection)
    }

    fn new(
        mut transport: Box<dyn Transport>,
        elicitation: Option<&Arc<dyn ElicitationHandler>>,
        roots: Option<&WorkspaceRoots>,
        list_changes: &watch::Sender<InventoryVersions>,
        modern: bool,
    ) -> Self {
        let elicitation = elicitation.cloned().map(ElicitationNotifications::new);
        let notifications = ServerNotifications {
            elicitation: if modern { None } else { elicitation.clone() },
            channel: Arc::default(),
            channel_sender: Arc::default(),
            roots: if modern { None } else { roots.cloned() },
            list_changes: list_changes.clone(),
            list_changed: Arc::new(AtomicU8::new(0)),
            disconnected: Arc::default(),
            progress: Arc::default(),
        };
        transport.set_notifications(notifications.clone());
        Self {
            transport,
            modern,
            modern_list_updates: 0,
            elicitation,
            roots: roots.cloned(),
            last_roots: notifications.roots.as_ref().map(WorkspaceRoots::list),
            notifications,
            info: None,
            instructions: None,
            next_id: 1,
            parallel_ids: Arc::new(AtomicU64::new(responses::FIRST_PARALLEL_ID)),
            forked: false,
            hook_turn: Arc::default(),
            supports_tools: false,
            supports_prompts: false,
            supports_resources: false,
            supports_skills: false,
            hook_window: None,
            buffered_reply: None,
            abandoned_ids: BTreeSet::new(),
        }
    }

    pub(super) fn client_capabilities(&self) -> Value {
        let mut capabilities = json!({});
        if self.elicitation.is_some() {
            capabilities["elicitation"] = json!({"form":{},"url":{}});
        }
        if self.roots.is_some() {
            capabilities["roots"] = if self.modern {
                json!({})
            } else {
                json!({"listChanged":true})
            };
        }
        capabilities
    }

    pub(super) async fn notify_roots_changed(&mut self) -> io::Result<()> {
        let Some(roots) = &self.notifications.roots else {
            return Ok(());
        };
        let latest = roots.list();
        if self.last_roots.as_ref() != Some(&latest) {
            tokio::time::timeout(
                timeout("MCP_TIMEOUT", 30_000),
                self.transport
                    .send(json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"})),
            )
            .await
            .map_err(|_| {
                io::Error::new(io::ErrorKind::TimedOut, "MCP roots notification timed out")
            })??;
            self.last_roots = Some(latest);
        }
        Ok(())
    }

    async fn probe(&mut self, mode: ReconnectMode) -> io::Result<Option<u8>> {
        let probe = self.request("server/discover", json!({}));
        let reply = if mode == ReconnectMode::Stdio {
            let limit = (timeout("MCP_TIMEOUT", 30_000) / 2).min(Duration::from_secs(3));
            match tokio::time::timeout(limit, probe).await {
                Ok(reply) => reply,
                Err(_) => return Ok(None),
            }
        } else {
            probe.await
        };
        match reply {
            Ok(Ok(reply)) => {
                if !reply["supportedVersions"]
                    .as_array()
                    .is_some_and(|versions| {
                        versions.iter().any(|version| version == MODERN_PROTOCOL)
                    })
                {
                    return Err(invalid("MCP server does not advertise protocol 2026-07-28"));
                }
                let capabilities = &reply["capabilities"];
                if !capabilities.is_object() {
                    return Err(invalid("MCP discovery response is missing capabilities"));
                }
                self.read_capabilities(capabilities, &reply["_meta"][SERVER_INFO_META]);
                self.read_instructions(&reply["instructions"]);
                Ok(Some(ListKind::supported(capabilities)))
            }
            Ok(Err(error)) if matches!(error.code(), -32022..=-32020) => {
                Err(rpc(Err(error)).unwrap_err())
            }
            Ok(Err(_)) => Ok(None),
            Err(error)
                if mode == ReconnectMode::Stdio
                    && matches!(
                        error.kind(),
                        io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
                    ) =>
            {
                Ok(None)
            }
            Err(error)
                if error
                    .get_ref()
                    .and_then(|cause| cause.downcast_ref::<HttpStatusError>())
                    .is_some_and(|status| matches!(status.0, 400 | 404 | 405 | 415)) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn read_capabilities(&mut self, capabilities: &Value, info: &Value) {
        self.info = info["name"]
            .as_str()
            .zip(info["version"].as_str())
            .map(|(name, version)| json!({"name":name,"version":version}));
        self.supports_tools = capabilities["tools"].is_object();
        self.supports_prompts = capabilities["prompts"].is_object();
        self.supports_resources = capabilities["resources"].is_object();
        self.supports_skills = self.modern
            && self.supports_resources
            && capabilities["extensions"][skills::EXTENSION].is_object();
    }

    fn read_instructions(&mut self, value: &Value) {
        self.instructions = value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty() && text.len() <= MAX_SERVER_INSTRUCTIONS_BYTES)
            .map(|text| {
                Arc::new(ConnectionInstructions {
                    text: text.into(),
                    channel: self.notifications.channel.get().is_some(),
                    disconnected: self.notifications.disconnected.clone(),
                })
            });
    }

    pub(super) fn instructions_ref(&self) -> Weak<ConnectionInstructions> {
        self.instructions
            .as_ref()
            .map_or_else(Weak::new, Arc::downgrade)
    }

    pub(super) async fn prompts(&mut self) -> io::Result<Vec<PromptDefinition>> {
        let entries = self.list("prompts/list", "prompts").await?;
        let mut names = BTreeSet::new();
        let mut prompts = Vec::new();
        for entry in entries {
            let definition: PromptDefinition = serde_json::from_value(entry)
                .map_err(|_| invalid("Invalid MCP prompt definition"))?;
            if definition.name.is_empty()
                || definition
                    .name
                    .contains(|ch: char| ch.is_whitespace() || ch.is_control())
                || !names.insert(definition.name.clone())
            {
                return Err(invalid("Invalid or duplicate MCP prompt name"));
            }
            let mut arguments = BTreeSet::new();
            if definition
                .arguments
                .iter()
                .any(|argument| argument.name.is_empty() || !arguments.insert(&argument.name))
            {
                return Err(invalid("Invalid or duplicate MCP prompt argument"));
            }
            prompts.push(definition);
        }
        Ok(prompts)
    }

    pub(super) async fn tools(
        &mut self,
        name: &str,
        omit_prefix: bool,
    ) -> io::Result<ToolInventory<DiscoveredTool>> {
        let mut tools = ToolInventory {
            entries: Vec::new(),
            omissions: BTreeMap::new(),
        };
        if !self.supports_tools {
            return Ok(tools);
        }
        let mut names = BTreeMap::new();
        for mut tool in self.list("tools/list", "tools").await? {
            let Some(remote) = tool["name"].as_str().filter(|name| valid_name(name)) else {
                continue;
            };
            let remote = remote.to_owned();
            let name = if omit_prefix {
                remote.clone()
            } else {
                qualified_name(name, &remote)
            };
            let status = tool_status(&name, &tool);
            let model_visible = tool_visible_to(&status, "model");
            if let Some(previous_visible) = names.get_mut(&name) {
                *previous_visible |= model_visible;
                eprintln!("MCP tool {name} omitted: duplicate tool name");
                tools.omissions.insert(
                    name,
                    ToolOmission {
                        reason: "duplicate tool name",
                        model_visible: *previous_visible,
                    },
                );
                continue;
            }
            names.insert(name.clone(), model_visible);
            let schema = tool["inputSchema"].take();
            let spec = model_tool_spec(
                name.clone(),
                tool["description"].as_str().unwrap_or(&remote),
                &schema,
            );
            let spec = if self.transport.supports_tool_headers() {
                spec.and_then(|spec| ToolHeaders::parse(&schema).map(|_| spec))
            } else {
                spec
            };
            let spec = match spec {
                Ok(spec) => spec,
                Err(reason) => {
                    eprintln!("MCP tool {name} omitted: {reason}");
                    tools.omissions.insert(
                        name,
                        ToolOmission {
                            reason,
                            model_visible,
                        },
                    );
                    continue;
                }
            };
            tools.entries.push(DiscoveredTool {
                remote,
                status,
                always_load: tool["_meta"]["anthropic/alwaysLoad"].as_bool(),
                requires_interaction: tool["_meta"]["anthropic/requiresUserInteraction"] == true,
                max_result_chars: output::annotated_limit(
                    &tool["_meta"]["anthropic/maxResultSizeChars"],
                ),
                spec,
                wire_schema: schema,
            });
        }
        tools
            .entries
            .retain(|tool| !tools.omissions.contains_key(&tool.spec.name));
        Ok(tools)
    }

    pub(super) async fn list(&mut self, method: &str, field: &str) -> io::Result<Vec<Value>> {
        let mut listed = Vec::new();
        let mut cursors = BTreeSet::new();
        let mut params = json!({});
        let mut definition_bytes = 0;
        loop {
            let mut page = rpc(self.request(method, params).await?)?;
            let Some(Value::Array(entries)) = page.get_mut(field).map(Value::take) else {
                return Err(invalid("MCP list response is missing its entries"));
            };
            if entries.len() + listed.len() > LIST_LIMIT {
                return Err(invalid("MCP server advertised too many entries"));
            }
            for entry in entries {
                definition_bytes += serde_json::to_vec(&entry)?.len();
                if definition_bytes > FRAME_LIMIT {
                    return Err(invalid("MCP server list entries exceed 2 MiB"));
                }
                listed.push(entry);
            }
            let Some(cursor) = page.get("nextCursor") else {
                return Ok(listed);
            };
            let cursor = cursor
                .as_str()
                .ok_or_else(|| invalid("invalid MCP pagination cursor"))?;
            if cursors.len() >= LIST_LIMIT || !cursors.insert(cursor.to_owned()) {
                return Err(invalid("MCP server did not finish listing entries"));
            }
            params = json!({"cursor":cursor});
        }
    }

    async fn request(
        &mut self,
        method: &str,
        params: Value,
    ) -> io::Result<Result<Value, RpcError>> {
        self.request_with_idle(WireRequest::new(method, params, None), None)
            .await
    }

    pub(super) async fn request_with_idle(
        &mut self,
        request: WireRequest<'_>,
        idle: Option<Duration>,
    ) -> io::Result<Result<Value, RpcError>> {
        if matches!(request.method, "skills/list" | "skills/get") && !self.supports_skills {
            return Err(invalid("MCP server does not support skills"));
        }
        let id = self.next_request_id();
        self.exchange(id, request, None, idle).await
    }

    pub(super) fn next_request_id(&mut self) -> u64 {
        if self.forked {
            return self.parallel_ids.fetch_add(1, AtomicOrdering::Relaxed);
        }
        let id = self.next_id;
        self.next_id += 1;
        id
    }
}
