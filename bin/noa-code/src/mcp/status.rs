use std::collections::BTreeMap;

use noa_code_core::mcp_tool_server as tool_server;
use noa_code_tools::mcp;
use serde_json::{Value, json};

use super::Connections;

impl Connections {
    pub fn metadata(&self) -> (Vec<Value>, Vec<Value>) {
        let inventory = self.inventory.read().expect("MCP servers");
        let servers = &inventory.entries;
        let summaries = servers
            .iter()
            .map(|(name, server)| json!({"name":server.definition.label(name),"status":server.sdk_state()}))
            .collect();
        let errors = servers.iter()
            .filter(|(_, server)| server.state == "failed" && !server.definition.url_placeholder())
            .map(|(name, server)| json!({"name":server.definition.label(name),"type":"connection_error","message":server.detail}))
            .collect();
        (summaries, errors)
    }

    pub(crate) fn diagnostic_usage(
        &self,
        calls: &BTreeMap<&str, usize>,
    ) -> Vec<(String, &'static str, usize)> {
        let mut by_server = BTreeMap::<_, usize>::new();
        for (&tool, &count) in calls {
            if let Some(server) = tool_server(tool) {
                *by_server.entry(server).or_default() += count;
            }
        }
        let inventory = self.inventory.read().expect("MCP servers");
        inventory
            .entries
            .iter()
            .map(|(name, server)| {
                (
                    server.definition.label(name).to_owned(),
                    server.presented_state(),
                    by_server.get(name.as_str()).copied().unwrap_or_default(),
                )
            })
            .collect()
    }

    pub fn tool_provenance(&self, tool_name: &str) -> Option<Value> {
        if !tool_name.starts_with("mcp__") {
            return None;
        }
        let policy = self.policy.as_ref()?;
        let inventory = self.inventory.read().expect("MCP servers");
        let (name, server) = inventory.entries.iter().find(|(_, server)| {
            server.host_tool(tool_name, policy).is_some()
                || server
                    .cached
                    .as_ref()
                    .is_some_and(|hit| hit.tools.iter().any(|tool| tool.spec.name == tool_name))
        })?;
        let source = if server.definition.sdk() {
            "sdk"
        } else {
            server.definition.source
        };
        Some(json!({"name":server.definition.label(name),"source":source}))
    }

    pub fn status(&self) -> Value {
        let inventory = self.inventory.read().expect("MCP servers");
        let servers = &inventory.entries;
        let servers: Vec<_> = servers.iter().map(|(name, server)| {
            let source = if server.definition.sdk() { "sdk" } else { server.definition.source };
            let state = server.sdk_state();
            let mut entry = json!({"name":server.definition.label(name),"status":state,"source":source,"scope":server.definition.source});
            if server.definition.sdk() {
                entry["transport"] = json!("sdk");
            }
            if let Some(info) = server.control.as_ref().and_then(mcp::ConnectionControl::server_info) {
                entry["serverInfo"] = info;
            }
            if matches!(state, "connected" | "cached") {
                let mut tools = self.policy.as_ref().map_or_else(Vec::new, |policy| server.tool_status(policy));
                if server.definition.sdk() {
                    let prefix = mcp::qualified_name(name, "");
                    for tool in &mut tools {
                        if let Some(name) = tool["name"].as_str().and_then(|name| name.strip_prefix(&prefix)) {
                            tool["name"] = json!(name);
                        }
                    }
                }
                entry["tools"] = json!(tools);
            } else if state != "pending" && (state != "disabled" || server.project_block.is_some())
                && let Some(error) = server.presented_detail()
            {
                entry["error"] = json!(error);
            }
            entry
        }).collect();
        json!({"mcpServers":servers})
    }
}
