use std::io;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

use super::inventory::{DiscoveredTool, tool_visible_to};
use super::requests::AdvertisedItem;
use super::timeouts::configured_tool_timeout;
use super::{
    AbortedToolCall, BackgroundCalls, ElicitationNotifications, HeaderMismatch, InputRound,
    MCP_HOOK_REQUEST, MessageTooLarge, ReconnectMode, RunningTool, Server, TaskMode, ToolPolicy,
    UnansweredToolCall, WireRequest, elicitation, output, qualified_name, tasks,
};
use crate::{Approval, ApprovalRequest, PermissionMode, PermissionRules, permissions::Access};

#[derive(Clone)]
pub struct McpTool {
    pub(super) tool: Arc<DiscoveredTool>,
    pub(super) server: Arc<Server>,
    pub(super) rules: Arc<PermissionRules>,
    pub(super) mode: PermissionMode,
    pub(super) approve: Approval,
}

pub(super) enum CallFailure {
    Tool(ToolOutput),
    Transport(io::Error),
}

#[derive(Clone, Copy)]
enum CallSource {
    Model,
    App,
    Hook,
    PermissionPrompt,
}

pub(super) enum RpcError {
    Other(i64),
    HeaderMismatch,
    InvalidToolHeaders(&'static str),
    InputRequired(InputRound),
    InvalidInputRound(&'static str),
    UnsupportedTask,
    UrlRequired {
        urls: Option<Vec<elicitation::RequiredUrl>>,
        session: Option<ElicitationNotifications>,
    },
}

impl RpcError {
    pub(super) fn code(&self) -> i64 {
        match self {
            Self::Other(code) => *code,
            Self::HeaderMismatch => HeaderMismatch::CODE,
            Self::InvalidToolHeaders(_) => -32602,
            Self::InputRequired(_) | Self::InvalidInputRound(_) => -32602,
            Self::UnsupportedTask => -32602,
            Self::UrlRequired { .. } => -32042,
        }
    }

    pub(super) fn tool_failure(self) -> CallFailure {
        let reason = match self {
            Self::UrlRequired {
                urls: Some(urls), ..
            } => {
                let urls = urls
                    .into_iter()
                    .map(|request| request.url)
                    .collect::<Vec<_>>()
                    .join("\n");
                format!(
                    "MCP tool requires URL authorization (-32042). Complete the authorization, then retry the tool call:\n{urls}"
                )
            }
            Self::UrlRequired { urls: None, .. } => {
                "MCP tool returned invalid URL elicitation data (-32042)".to_owned()
            }
            Self::Other(code) => format!("MCP tool returned JSON-RPC error {code}"),
            Self::HeaderMismatch => HeaderMismatch.to_string(),
            Self::InvalidToolHeaders(reason) => reason.to_owned(),
            Self::InputRequired(_) => "MCP server requires another round of input".into(),
            Self::InvalidInputRound(reason) => reason.to_owned(),
            Self::UnsupportedTask => "Unsupported result type 'task' for tools/call".into(),
        };
        CallFailure::Tool(ToolOutput::error(reason))
    }
}

impl CallFailure {
    pub(super) fn into_output(self) -> ToolOutput {
        match self {
            Self::Tool(output) => output,
            Self::Transport(error)
                if error.get_ref().is_some_and(|cause| {
                    cause.is::<AbortedToolCall>() || cause.is::<UnansweredToolCall>()
                }) =>
            {
                ToolOutput::error(error.to_string())
            }
            Self::Transport(error) if error.kind() == io::ErrorKind::TimedOut => {
                ToolOutput::error("MCP tool call timed out")
            }
            Self::Transport(error) => ToolOutput::error(format!("MCP connection failed: {error}")),
        }
    }
}

impl McpTool {
    pub fn validates_input(&self, input: &Value) -> bool {
        crate::hooks::valid_tool_input(&self.tool.wire_schema, input)
    }

    pub fn status(&self) -> &Value {
        &self.tool.status
    }

    pub fn name(&self) -> &str {
        &self.tool.spec.name
    }

    pub fn always_load(&self) -> Option<bool> {
        self.tool.always_load
    }

    pub fn requires_user_interaction(&self) -> bool {
        self.tool.requires_interaction
    }

    pub fn visible_to(&self, audience: &str) -> bool {
        tool_visible_to(&self.tool.status, audience)
    }

    fn access(&self) -> Access {
        self.access_for(CallSource::Model)
    }

    fn access_for(&self, source: CallSource) -> Access {
        if !self.server.has_tool(&self.tool) {
            return Access::Deny;
        }
        let policy = match self.server.connector.tool_policy(&self.tool.remote) {
            ToolPolicy::Default => Access::Allow,
            ToolPolicy::Ask => Access::Ask,
            ToolPolicy::Deny => Access::Deny,
        };
        let policy = if self.tool.requires_interaction {
            policy.max(Access::Ask)
        } else {
            policy
        };
        if self.server.connector.omit_tool_prefix() {
            let qualified = qualified_name(&self.server.name, &self.tool.remote);
            tool_access_for(
                [self.name(), qualified.as_str()],
                &self.rules,
                self.mode,
                policy,
                source,
            )
        } else {
            tool_access(self.name(), &self.rules, self.mode, policy, source)
        }
    }

    async fn authorize(
        &self,
        input: Value,
        limit: Duration,
        source: CallSource,
    ) -> Result<Value, ToolOutput> {
        let access = self.access_for(source);
        let target = format!("{} {}", self.name(), input);
        let request = ApprovalRequest::Tool {
            name: "MCP tool",
            target: &target,
        };
        if crate::approval::has_permission_prompt() {
            let replacement = access.check_input(self.approve, request, &input).await?;
            self.access_for(source).reject_denial()?;
            let Some(replacement) = replacement else {
                return Ok(input);
            };
            let confirmed = if replacement.from_hook
                && (self.rules.mcp_rule(self.name()) == Some(Access::Ask)
                    || matches!(
                        self.server.connector.tool_policy(&self.tool.remote),
                        ToolPolicy::Ask
                    )) {
                crate::approval::confirm_rewrite(request, &replacement.input).await?
            } else {
                None
            };
            self.access_for(source).reject_denial()?;
            return Ok(confirmed.unwrap_or(replacement.input));
        }
        if access.requires_approval()
            && let Some(approval) = self.server.connector.approve_tool(self.name(), &input)
        {
            let adjusted = self
                .server
                .until_connected(async {
                    tokio::time::timeout(limit, approval).await.map_err(|_| {
                        io::Error::new(
                            io::ErrorKind::TimedOut,
                            "SDK MCP permission request timed out",
                        )
                    })?
                })
                .await
                .map_err(|error| ToolOutput::rejected(error.to_string()))?;
            if self.access_for(source) == Access::Deny {
                return Err(ToolOutput::rejected("denied by Claude Code settings"));
            }
            return Ok(adjusted);
        }
        access.check(self.approve, request)?;
        Ok(input)
    }

    async fn call(&self, input: Value, source: CallSource) -> Result<Value, CallFailure> {
        let (params, deadline) = self.prepare_call(input, source).await?;
        self.execute_call(params, source, deadline, TaskMode::Disabled)
            .await
    }

    async fn prepare_call(
        &self,
        input: Value,
        source: CallSource,
    ) -> Result<(Value, tokio::time::Instant), CallFailure> {
        if !self.server.online() {
            return Err(CallFailure::Transport(io::Error::new(
                io::ErrorKind::NotConnected,
                "MCP server is unavailable",
            )));
        }
        if !input.is_object() {
            return Err(CallFailure::Tool(ToolOutput::rejected(
                "MCP tool arguments must be an object",
            )));
        }
        let limit = configured_tool_timeout(self.server.tool_timeout)
            .unwrap_or(Duration::from_millis(100_000_000));
        let input = self
            .authorize(input, limit, source)
            .await
            .map_err(CallFailure::Tool)?;
        let params = json!({"name":self.tool.remote,"arguments":input});
        Ok((params, tokio::time::Instant::now() + limit))
    }

    async fn execute_call(
        &self,
        params: Value,
        source: CallSource,
        deadline: tokio::time::Instant,
        mode: TaskMode,
    ) -> Result<Value, CallFailure> {
        let result = self
            .server
            .until_connected(async {
                tokio::time::timeout_at(
                    deadline,
                    self.call_authorized(params, source, deadline, mode),
                )
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "MCP tool call timed out"))
            })
            .await
            .map_err(CallFailure::Transport)??;
        let result = if result["resultType"] == "task" {
            let id = tasks::task_id(&result).ok_or_else(|| {
                CallFailure::Tool(ToolOutput::error(format!(
                    "MCP server {:?} returned a malformed task handle for tool {:?}",
                    self.server.name, self.tool.remote
                )))
            })?;
            if tasks::TaskStatus::parse(&result).is_none() {
                return Err(RpcError::UnsupportedTask.tool_failure());
            }
            tasks::track(&self.server, id, mode, deadline).await?
        } else {
            result
        };
        if result["content"].is_array() {
            Ok(result)
        } else {
            Err(CallFailure::Tool(ToolOutput::error(
                "MCP server returned an invalid tool result",
            )))
        }
    }

    async fn call_authorized(
        &self,
        params: Value,
        source: CallSource,
        deadline: tokio::time::Instant,
        mode: TaskMode,
    ) -> Result<Value, CallFailure> {
        let mut request = WireRequest::new("tools/call", params, Some(&self.tool));
        request.tasks = mode != TaskMode::Disabled;
        request.parallel = matches!(source, CallSource::Model) && self.tool.read_only();
        let mut result = self
            .server
            .request_on(
                request.clone(),
                deadline.saturating_duration_since(tokio::time::Instant::now()),
                None,
                Some(AdvertisedItem::Tool(&self.tool)),
            )
            .await
            .map_err(CallFailure::Transport)?;
        if let Err(RpcError::UrlRequired {
            urls: Some(urls),
            session: Some(session),
        }) = &result
            && !matches!(source, CallSource::Hook | CallSource::PermissionPrompt)
            && await_url_authorization(session, urls, source, deadline).await?
        {
            result = self
                .server
                .request_on(
                    request,
                    deadline.saturating_duration_since(tokio::time::Instant::now()),
                    Some(session),
                    Some(AdvertisedItem::Tool(&self.tool)),
                )
                .await
                .map_err(CallFailure::Transport)?;
        }
        result.map_err(RpcError::tool_failure)
    }

    pub async fn call_for_app(&self, input: Value) -> Result<Value, String> {
        if !self.visible_to("app") {
            return Err(format!("MCP tool is unavailable to apps: {}", self.name()));
        }
        let mut result = self
            .call(input, CallSource::App)
            .await
            .map_err(|error| error.into_output().content)?;
        strip_reserved_meta(&mut result);
        if let Some(blocks) = result["content"].as_array_mut() {
            for block in blocks {
                strip_reserved_meta(block);
                if let Some(resource) = block.get_mut("resource") {
                    strip_reserved_meta(resource);
                }
            }
        }
        Ok(result)
    }

    pub async fn call_for_hook(&self, input: Value) -> io::Result<Value> {
        self.call_for_control(input, CallSource::Hook).await
    }

    pub async fn call_for_permission_prompt(&self, input: Value) -> io::Result<Value> {
        self.call_for_control(input, CallSource::PermissionPrompt)
            .await
    }

    async fn call_for_control(&self, input: Value, source: CallSource) -> io::Result<Value> {
        MCP_HOOK_REQUEST
            .scope(
                (),
                crate::hooks::with_tool_approval(self.name().to_owned(), self.call(input, source)),
            )
            .await
            .map_err(|error| match error {
                CallFailure::Transport(error)
                    if error.kind() == io::ErrorKind::TimedOut
                        || error
                            .get_ref()
                            .is_some_and(|cause| cause.is::<MessageTooLarge>()) =>
                {
                    error
                }
                error => io::Error::other(error.into_output().content),
            })
    }
}

async fn await_url_authorization(
    session: &ElicitationNotifications,
    urls: &[elicitation::RequiredUrl],
    source: CallSource,
    deadline: tokio::time::Instant,
) -> Result<bool, CallFailure> {
    let fulfill = session.fulfill(urls, matches!(source, CallSource::App), deadline.into_std());
    let result = if let Some(call) = RunningTool::current() {
        let _waiting = call.waiting_for_input();
        tokio::select! {
            biased;
            _ = call.until_stopped() => return Err(CallFailure::Tool(ToolOutput::error("MCP tool call stopped."))),
            result = fulfill => result,
        }
    } else {
        fulfill.await
    };
    result.map_err(|reason| CallFailure::Tool(ToolOutput::error(reason)))
}

pub fn remote_tool_available(name: &str, rules: &PermissionRules, mode: PermissionMode) -> bool {
    tool_access(name, rules, mode, Access::Allow, CallSource::Model) != Access::Deny
}

fn tool_access(
    name: &str,
    rules: &PermissionRules,
    mode: PermissionMode,
    policy: Access,
    source: CallSource,
) -> Access {
    let access = if matches!(source, CallSource::PermissionPrompt) {
        rules.mcp_permission_prompt_access(name, mode)
    } else {
        rules.mcp_access(name, mode)
    }
    .max(policy);
    if access.requires_approval() && rules.prompts_disabled() {
        Access::Deny
    } else {
        access
    }
}

fn tool_access_for<'a>(
    names: impl IntoIterator<Item = &'a str>,
    rules: &PermissionRules,
    mode: PermissionMode,
    policy: Access,
    source: CallSource,
) -> Access {
    let access = if matches!(source, CallSource::PermissionPrompt) {
        names
            .into_iter()
            .map(|name| rules.mcp_permission_prompt_access(name, mode))
            .max()
            .unwrap_or(Access::Ask)
    } else {
        rules.mcp_access_for(names, mode)
    }
    .max(policy);
    if access.requires_approval() && rules.prompts_disabled() {
        Access::Deny
    } else {
        access
    }
}

#[async_trait]
impl Tool for McpTool {
    fn available(&self) -> bool {
        self.server.online() && self.access() != Access::Deny
    }

    fn spec(&self) -> ToolSpec {
        self.tool.spec.clone()
    }

    fn result_char_limit(&self, output: &ToolOutput) -> usize {
        noa_code_core::TOOL_RESULT_MAX_CHARS.max(output.content.chars().count())
    }

    fn requires_serial_execution(&self) -> bool {
        !self.tool.read_only() || self.access() != Access::Allow
    }

    fn interruptible(&self) -> bool {
        self.server.connector.cancelable_requests()
    }

    async fn run(&self, input: Value, _cx: &ToolContext) -> ToolOutput {
        let limits = output::ResultLimits::current(self.tool.max_result_chars);
        if let Some(policy) = BackgroundCalls::current()
            && (self.server.connector.reconnect_mode() != ReconnectMode::Manual
                || self.server.connector.cancelable_requests())
        {
            let (params, deadline) = match self.prepare_call(input, CallSource::Model).await {
                Ok(prepared) => prepared,
                Err(error) => return error.into_output(),
            };
            let tool = self.clone();
            let mode = policy.task_mode();
            return policy
                .run(self.name().to_owned(), RunningTool::new(), async move {
                    tool.execute_call(params, CallSource::Model, deadline, mode)
                        .await
                        .map_or_else(CallFailure::into_output, |value| {
                            limits.tool(
                                value,
                                RunningTool::current().is_some_and(|call| call.adopted()),
                            )
                        })
                })
                .await;
        }
        self.call(input, CallSource::Model)
            .await
            .map_or_else(CallFailure::into_output, |value| limits.tool(value, false))
    }
}

pub(super) fn strip_reserved_meta(value: &mut Value) {
    if let Some(Value::Object(meta)) = value.get_mut("_meta") {
        meta.retain(|key, _| !key.starts_with("com.anthropic/"));
    }
}
