use std::io;
use std::sync::Arc;
use std::time::Duration;

use noa_code_core::mcp_tool_server as tool_server;
use noa_code_tools::mcp;
use serde_json::{Value, json};

use super::{Connections, TOOL_CONNECTION_WAIT};

fn permission_prompt_decision(response: &Value) -> Result<Value, String> {
    let invalid = || {
        "Permission prompt tool returned an invalid result. Expected a single text block with a JSON permission decision.".to_owned()
    };
    if response["isError"] == true || response.get("structuredContent").is_some() {
        return Err(invalid());
    }
    let [block] = response["content"]
        .as_array()
        .ok_or_else(invalid)?
        .as_slice()
    else {
        return Err(invalid());
    };
    let text = block["text"]
        .as_str()
        .filter(|_| block["type"] == "text")
        .ok_or_else(invalid)?;
    let decision: Value = serde_json::from_str(text).map_err(|_| invalid())?;
    match decision["behavior"].as_str() {
        Some("allow") if decision.get("updatedInput").is_none_or(Value::is_object) => Ok(decision),
        Some("deny") if decision["message"].is_string() => Ok(decision),
        _ => Err(invalid()),
    }
}

impl Connections {
    pub(super) fn connected_tool(&self, name: &str) -> Option<mcp::McpTool> {
        let server = self.get(&self.server_for_tool(name)?)?;
        server.host_tool(name, self.policy.as_ref()?)
    }

    pub(crate) fn tool_requires_user_interaction(&self, name: &str) -> Option<bool> {
        self.connected_tool(name)
            .map(|tool| tool.requires_user_interaction())
    }

    pub(crate) fn check_permission_prompt_tool(&self, name: &str) -> Result<(), String> {
        if self.connected_tool(name).is_some() {
            return Ok(());
        }
        let inventory = self.inventory.read().expect("MCP servers");
        let mut tools: Vec<_> = inventory
            .entries
            .values()
            .filter(|entry| entry.state == "connected")
            .flat_map(|entry| {
                self.policy
                    .iter()
                    .flat_map(|policy| entry.host_tools(policy))
            })
            .map(|tool| tool.name().to_owned())
            .collect();
        tools.sort_unstable();
        let tools = tools.join(", ");
        let tools = if tools.is_empty() { "none" } else { &tools };
        Err(format!(
            "MCP tool {name} (passed via --permission-prompt-tool) not found. Available MCP tools: {tools}"
        ))
    }

    pub(crate) async fn permission_prompt(
        &self,
        prompt: &str,
        tool: &str,
        id: &str,
        input: &Value,
    ) -> Result<Value, String> {
        let server = self
            .connected_tool(prompt)
            .ok_or_else(|| format!("MCP permission prompt tool {prompt} is unavailable"))?;
        let arguments = json!({"tool_name":tool,"input":input,"tool_use_id":id});
        let response =
            noa_code_tools::without_permission_prompt(server.call_for_permission_prompt(arguments))
                .await
                .map_err(|error| format!("Permission prompt tool failed: {error}"))?;
        permission_prompt_decision(&response)
    }

    pub async fn call_tool(&self, request: &Value) -> Result<Value, String> {
        let name = request["tool"]
            .as_str()
            .ok_or("mcp_call: tool must be a string")?;
        let Some(server) = tool_server(name) else {
            return Err(format!("Not a fully-qualified MCP tool name: {name}"));
        };
        let entry = self
            .entry_for_use(server, TOOL_CONNECTION_WAIT)
            .await
            .filter(|entry| entry.state == "connected")
            .ok_or_else(|| format!("MCP server not connected: {server}"))?;
        if entry.definition.sdk() {
            return Err(format!(
                "mcp_call does not support SDK MCP servers. SDK servers are caller-provided — invoke {server} directly."
            ));
        }
        let policy = self.policy.as_ref().expect("MCP connection policy");
        let tool = entry
            .host_tool(name, policy)
            .ok_or_else(|| format!("MCP tool is unavailable: {name}"))?;
        let mut supplied = ["arguments", "args", "input"]
            .into_iter()
            .filter_map(|key| request.get(key));
        let input = supplied.next().cloned().unwrap_or_else(|| json!({}));
        if supplied.next().is_some() {
            return Err("mcp_call: specify tool arguments once".into());
        }
        tool.call_for_app(input).await
    }

    pub(crate) async fn call_hook_tool(
        &self,
        server: &str,
        tool: &str,
        input: Value,
        wait: Option<Duration>,
    ) -> io::Result<Value> {
        let (name, entry) = {
            let inventory = self.inventory.read().expect("MCP servers");
            let name = inventory.key(server).ok_or_else(|| {
                io::Error::other(format!("MCP server {server:?} is not configured"))
            })?;
            (name.to_owned(), inventory.entries[name].clone())
        };
        let unavailable = || io::Error::other(format!("MCP server {server:?} is not connected"));
        let entry = if let Some(wait) = wait
            && entry.cached.is_some()
        {
            self.use_cached(&name, entry, wait)
                .await
                .ok_or_else(unavailable)?
        } else if let Some(wait) = wait
            && entry.pending.is_some()
        {
            self.wait_for_connections(wait, |key, current| {
                key == name && std::ptr::eq(current, entry.as_ref())
            })
            .await;
            self.get(&name)
                .filter(|current| Arc::ptr_eq(&current.definition, &entry.definition))
                .ok_or_else(unavailable)?
        } else {
            entry
        };
        if entry.state != "connected" {
            return Err(unavailable());
        }
        let qualified = mcp::qualified_name(&name, tool);
        let policy = self.policy.as_ref().expect("MCP connection policy");
        let tool = entry.host_tool(&qualified, policy).ok_or_else(|| {
            io::Error::other(format!("MCP tool {tool:?} is unavailable on {server:?}"))
        })?;
        tool.call_for_hook(input).await
    }
}
