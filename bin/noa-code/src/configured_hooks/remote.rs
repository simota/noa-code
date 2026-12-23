use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use noa_code_tools::hooks::HookOnce;
use serde_json::{Value, json};

use super::http::HttpHook;
use super::mcp_tool::McpHook;
use super::model::ModelHook;
use super::runtime::HookTimings;

#[derive(Clone)]
pub(crate) struct RemoteHook {
    pub(super) handler: RemoteHandler,
    pub(super) once: Option<HookOnce>,
    pub(super) timings: HookTimings,
}

impl PartialEq for RemoteHook {
    fn eq(&self, other: &Self) -> bool {
        self.handler == other.handler && self.once == other.once
    }
}

#[derive(Clone, PartialEq)]
pub(super) enum RemoteHandler {
    Http(HttpHook),
    Mcp(McpHook),
    Model(ModelHook),
}

impl RemoteHandler {
    pub(super) fn plugin_mut(&mut self) -> &mut Option<PathBuf> {
        match self {
            Self::Http(hook) => &mut hook.definition.plugin,
            Self::Mcp(hook) => &mut hook.definition.plugin,
            Self::Model(hook) => &mut hook.definition.plugin,
        }
    }

    pub(super) fn managed(&self) -> bool {
        match self {
            Self::Http(hook) => hook.managed,
            Self::Mcp(hook) => hook.managed,
            Self::Model(hook) => hook.managed,
        }
    }

    pub(super) fn same_definition(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Http(left), Self::Http(right)) => left.definition == right.definition,
            (Self::Mcp(left), Self::Mcp(right)) => left.definition == right.definition,
            (Self::Model(left), Self::Model(right)) => left.definition == right.definition,
            _ => false,
        }
    }

    pub(super) fn condition(&self) -> Option<&str> {
        match self {
            Self::Http(hook) => hook.definition.condition.as_deref(),
            Self::Mcp(hook) => hook.definition.condition.as_deref(),
            Self::Model(hook) => hook.definition.condition.as_deref(),
        }
    }

    pub(super) fn enabled(&self) -> bool {
        match self {
            Self::Http(hook) => hook.allowed(),
            Self::Mcp(hook) => hook.enabled(),
            Self::Model(_) => true,
        }
    }

    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::Http(_) => "HTTP",
            Self::Mcp(_) => "MCP",
            Self::Model(hook) => hook.name(),
        }
    }

    pub(super) fn timeout(&self) -> Option<Duration> {
        match self {
            Self::Http(hook) => hook.timeout,
            Self::Mcp(hook) => hook.timeout,
            Self::Model(hook) => Some(hook.timeout),
        }
    }
}

pub(super) enum HookReply {
    Text(String),
    Json(Value),
    Skipped,
}

impl HookReply {
    pub(super) fn into_value(self, event: &str) -> Value {
        match self {
            Self::Json(reply) => reply,
            Self::Text(text)
                if !text.is_empty()
                    && matches!(
                        event,
                        "SessionStart" | "UserPromptSubmit" | "UserPromptExpansion"
                    ) =>
            {
                json!({"hookSpecificOutput":{
                    "hookEventName":event,
                    "additionalContext":text.chars().take(10_000).collect::<String>()
                }})
            }
            Self::Text(_) | Self::Skipped => json!({}),
        }
    }
}

impl RemoteHook {
    pub(super) fn blocks_on_failure(&self) -> bool {
        match &self.handler {
            RemoteHandler::Http(hook) => hook.block_on_failure,
            RemoteHandler::Mcp(hook) => hook.block_on_failure,
            RemoteHandler::Model(_) => false,
        }
    }

    pub(super) async fn event(
        &self,
        cwd: &Path,
        input: &[u8],
        timeout: Duration,
    ) -> io::Result<HookReply> {
        let payload: Value = serde_json::from_slice(input).map_err(io::Error::other)?;
        let event = payload["hook_event_name"].as_str().unwrap_or_default();
        let valid = |output: &Value| crate::sdk_hooks::valid_output(event, output);
        self.call(cwd, input, event, timeout, valid).await
    }

    pub(super) async fn call(
        &self,
        cwd: &Path,
        input: &[u8],
        event: &str,
        timeout: Duration,
        valid: impl FnOnce(&Value) -> bool,
    ) -> io::Result<HookReply> {
        HookOnce::run(
            self.once.as_ref(),
            async {
                let started = Instant::now();
                let result = match &self.handler {
                    RemoteHandler::Http(hook) => hook.call(input, timeout, valid).await,
                    RemoteHandler::Mcp(hook) => {
                        let payload: Value =
                            serde_json::from_slice(input).map_err(io::Error::other)?;
                        let event_name = payload["hook_event_name"].as_str().unwrap_or_default();
                        hook.call(&payload, event_name, timeout, valid).await
                    }
                    RemoteHandler::Model(hook) => {
                        let payload: Value =
                            serde_json::from_slice(input).map_err(io::Error::other)?;
                        hook.call(cwd, &payload, event).await.map(HookReply::Json)
                    }
                };
                self.timings.record(event, started.elapsed());
                result
            },
            |outcome| match outcome {
                Ok(HookReply::Text(_)) => true,
                Ok(HookReply::Json(response)) => HookOnce::accepts_response(event, response),
                Ok(HookReply::Skipped) | Err(_) => false,
            },
        )
        .await
        .unwrap_or(Ok(HookReply::Skipped))
    }
}
