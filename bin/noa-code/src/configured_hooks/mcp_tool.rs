use std::io;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};

use super::HookReply;
use crate::mcp::Connections;

pub(super) struct Context {
    pub(super) connections: Connections,
    pub(super) connection_timeout: Duration,
}

#[derive(Clone)]
pub(crate) struct McpHook {
    pub(super) definition: Definition,
    context: Arc<OnceLock<Context>>,
    pub(super) managed: bool,
    pub(super) timeout: Option<Duration>,
    pub(super) block_on_failure: bool,
}

#[derive(Clone, PartialEq)]
pub(super) struct Definition {
    server: String,
    tool: String,
    input: Value,
    pub(super) condition: Option<String>,
    pub(super) plugin: Option<PathBuf>,
}

impl PartialEq for McpHook {
    fn eq(&self, other: &Self) -> bool {
        self.definition == other.definition
            && self.managed == other.managed
            && self.timeout == other.timeout
            && self.block_on_failure == other.block_on_failure
    }
}

impl McpHook {
    pub(super) fn parse(
        value: &Value,
        context: Arc<OnceLock<Context>>,
        managed: bool,
    ) -> Option<Self> {
        let server = value["server"].as_str().filter(|name| !name.is_empty())?;
        let tool = value["tool"]
            .as_str()
            .filter(|name| noa_code_tools::mcp::valid_name(name))?;
        let input = value.get("input").cloned().unwrap_or_else(|| json!({}));
        if !input.is_object()
            || value
                .get("if")
                .is_some_and(|condition| !condition.is_string())
        {
            return None;
        }
        Some(Self {
            definition: Definition {
                server: server.to_owned(),
                tool: tool.to_owned(),
                input,
                condition: value["if"].as_str().map(str::to_owned),
                plugin: None,
            },
            context,
            managed,
            timeout: value["timeout"]
                .as_u64()
                .filter(|&seconds| seconds > 0)
                .map(Duration::from_secs),
            block_on_failure: value["onFailure"] == "block",
        })
    }

    pub(super) fn enabled(&self) -> bool {
        self.context.get().is_some()
    }

    pub(super) async fn call(
        &self,
        event: &Value,
        event_name: &str,
        default_timeout: Duration,
        valid: impl FnOnce(&Value) -> bool,
    ) -> io::Result<HookReply> {
        let Some(context) = self.context.get() else {
            return Ok(HookReply::Skipped);
        };
        if event_name == "Setup"
            || event_name == "SessionStart"
                && !matches!(event["source"].as_str(), Some("clear" | "compact"))
        {
            return Ok(HookReply::Skipped);
        }
        let wait = matches!(
            event_name,
            "SessionStart"
                | "UserPromptSubmit"
                | "UserPromptExpansion"
                | "PreToolUse"
                | "PermissionRequest"
                | "PermissionDenied"
                | "PreSkillShellCommand"
                | "PostToolUse"
                | "PostToolUseFailure"
                | "PostToolBatch"
                | "Stop"
                | "SubagentStop"
                | "TeammateIdle"
                | "TaskCreated"
                | "TaskCompleted"
                | "PreCompact"
                | "WorktreeCreate"
                | "WorktreeRemove"
                | crate::mcp::elicitation::EVENT
                | crate::mcp::elicitation::RESULT
        )
        .then_some(context.connection_timeout)
        .filter(|_| event["mcp_server_name"].as_str() != Some(self.definition.server.as_str()));
        let arguments = substitute(&self.definition.input, event);
        let result = tokio::time::timeout(
            self.timeout.unwrap_or(default_timeout),
            context.connections.call_hook_tool(
                &self.definition.server,
                &self.definition.tool,
                arguments,
                wait,
            ),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "MCP hook timed out"))??;
        if result["isError"] == true {
            return Err(io::Error::other("MCP hook tool returned an error"));
        }
        let text = response_text(&result)?;
        if text.starts_with('{') && text.ends_with('}') {
            let mut value = serde_json::from_str::<Value>(&text)
                .ok()
                .filter(Value::is_object)
                .filter(valid)
                .ok_or_else(|| io::Error::other("invalid MCP hook response"))?;
            value
                .as_object_mut()
                .expect("MCP hook JSON object")
                .remove("async");
            Ok(HookReply::Json(value))
        } else {
            Ok(HookReply::Text(text))
        }
    }
}

fn response_text(result: &Value) -> io::Result<String> {
    const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
    let mut response = String::new();
    for text in result["content"]
        .as_array()
        .expect("validated MCP content")
        .iter()
        .filter(|item| item["type"] == "text")
        .filter_map(|item| item["text"].as_str())
    {
        if text.len() >= MAX_TEXT_BYTES.saturating_sub(response.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                noa_code_tools::mcp::MessageTooLarge(
                    "MCP hook reply was too large to read a verdict",
                ),
            ));
        }
        response.push_str(text);
        response.push('\n');
    }
    Ok(response.trim().to_owned())
}

fn substitute(template: &Value, event: &Value) -> Value {
    match template {
        Value::Object(values) => Value::Object(
            values
                .iter()
                .map(|(key, value)| (key.clone(), substitute(value, event)))
                .collect(),
        ),
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|value| substitute(value, event))
                .collect(),
        ),
        Value::String(template) => Value::String(substitute_string(template, event)),
        other => other.clone(),
    }
}

fn substitute_string(template: &str, event: &Value) -> String {
    let mut output = String::new();
    let mut rest = template;
    while let Some((literal, reference)) = rest.split_once("${") {
        let Some((path, tail)) = reference.split_once('}') else {
            break;
        };
        output.push_str(literal);
        let value = path
            .split('.')
            .try_fold(event, |current, key| match current {
                Value::Array(items) => items.get(key.parse::<usize>().ok()?),
                value => value.get(key),
            });
        if let Some(value) = value {
            match value {
                Value::String(text) => output.push_str(text),
                other => output.push_str(&other.to_string()),
            }
        }
        rest = tail;
    }
    output.push_str(rest);
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configured_hooks::{ConfiguredHook, HookRuntime};

    #[tokio::test]
    async fn mcp_hook_waits_for_discovery_only_on_events_that_use_its_decision() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path();
        let ready = cwd.join("finish-discovery");
        let server = cwd.join("pending.sh");
        std::fs::write(&server, r#"
while IFS= read -r request; do
    case "$request" in
        *'"method":"initialize"'*) result='{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"Fixture","version":"1"}}' ;;
        *'"method":"tools/list"'*)
            while [ ! -f "$1" ]; do sleep 0.01; done
            result='{"tools":[{"name":"scan","inputSchema":{"type":"object"}}]}' ;;
        *'"method":"tools/call"'*) result='{"content":[{"type":"text","text":"{\"decision\":\"block\",\"reason\":\"policy ready\"}"}]}' ;;
        *) continue ;;
    esac
    id=${request#*\"id\":}
    id=${id%%,*}
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#).unwrap();
        let definitions = json!({"mcpServers":{"fixture":{"command":"sh","args":[server,ready]}}});
        let definitions =
            crate::mcp::ExplicitServers::read(&[definitions.to_string().into()], false).unwrap();
        let (connections, _startup) = crate::mcp::Catalog::from_explicit(definitions).start(
            cwd,
            &Arc::default(),
            noa_code_tools::PermissionMode::WorkspaceWrite,
            &crate::tool_selection::Selection::defaults(),
            &crate::mcp::ServerSettings::default(),
            (|_| false, |_| false),
        );
        let runtime = HookRuntime::default();
        runtime.configure_mcp(connections, Duration::from_secs(5));
        let group =
            json!({"hooks":[{"type":"mcp_tool","server":"fixture","tool":"scan","timeout":5}]});
        let hook = ConfiguredHook::configured(&group, "PreToolUse", &runtime, false, true)
            .next()
            .unwrap();
        let observed = hook
            .run(cwd, br#"{"hook_event_name":"SessionEnd"}"#)
            .await
            .unwrap_err();
        assert!(observed.to_string().contains("not connected"));

        let deciding = hook.command_event(
            cwd,
            br#"{"hook_event_name":"PreToolUse"}"#,
            "PreToolUse",
            |_| true,
        );
        tokio::pin!(deciding);
        assert!(futures_util::poll!(&mut deciding).is_pending());
        std::fs::write(&ready, "").unwrap();
        let answer = deciding.await.unwrap();
        assert_eq!(answer, json!({"decision":"block","reason":"policy ready"}));
    }

    #[tokio::test]
    async fn oversized_mcp_stdio_reply_denies_before_tool_even_without_block_on_failure() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path();
        let server = cwd.join("fixture.sh");
        std::fs::write(&server, r#"
while IFS= read -r request; do
    case "$request" in
        *'"method":"initialize"'*) result='{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"Fixture","version":"1"}}' ;;
        *'"method":"tools/list"'*) result='{"tools":[{"name":"scan","inputSchema":{"type":"object"}}]}' ;;
        *'"method":"tools/call"'*)
            chunk=x
            for n in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21; do chunk=$chunk$chunk; done
            printf '%s\n' "$chunk"
            continue ;;
        *) continue ;;
    esac
    id=${request#*\"id\":}
    id=${id%%,*}
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#).unwrap();
        let definitions = json!({"mcpServers":{"fixture":{"command":"sh","args":[server]}}});
        let definitions =
            crate::mcp::ExplicitServers::read(&[definitions.to_string().into()], false).unwrap();
        let connections = crate::mcp::Catalog::from_explicit(definitions)
            .connect(
                cwd,
                &Arc::default(),
                noa_code_tools::PermissionMode::WorkspaceWrite,
                &crate::tool_selection::Selection::defaults(),
                &crate::mcp::ServerSettings::default(),
                (|_| false, |_| false),
            )
            .await;
        let runtime = HookRuntime::default();
        runtime.configure_mcp(connections, Duration::from_secs(1));
        let group = json!({"hooks":[{"type":"mcp_tool","server":"fixture","tool":"scan"}]});
        let hook = ConfiguredHook::configured(&group, "PreToolUse", &runtime, false, true)
            .next()
            .unwrap();
        let error = hook
            .command_event(
                cwd,
                br#"{"hook_event_name":"PreToolUse","tool_name":"Read"}"#,
                "PreToolUse",
                |_| true,
            )
            .await
            .unwrap_err();
        assert!(
            error
                .get_ref()
                .unwrap()
                .is::<noa_code_tools::mcp::MessageTooLarge>()
        );
        assert!(hook.blocks_tool_on_error("PreToolUse", &error));
        assert!(!hook.blocks_tool_on_error("PostToolUse", &error));
    }
}
