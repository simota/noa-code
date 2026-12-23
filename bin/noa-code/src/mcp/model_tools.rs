use std::collections::BTreeMap;
use std::sync::Arc;

use noa_code_agent::ToolResolution;
use noa_code_core::{Tool, mcp_tool_server as tool_server};
use noa_code_tools::{PermissionMode, mcp};

use super::cached_tool::{CachedTool, CappedDescriptionTool};
use super::{Connections, TOOL_CONNECTION_WAIT, search, truncate_chars};

impl Connections {
    pub fn model_tools(&self) -> Vec<Box<dyn Tool>> {
        let (candidates, mut tools) = self.model_inventory();
        tools.extend(
            candidates
                .into_iter()
                .map(|candidate| self.cap_tool_description(candidate.tool, false)),
        );
        tools.sort_by_cached_key(|tool| tool.spec().name);
        tools
    }

    pub(super) fn cap_tool_description(
        &self,
        tool: Box<dyn Tool>,
        via_search: bool,
    ) -> Box<dyn Tool> {
        let Some(policy) = &self.policy else {
            return tool;
        };
        let limit = if via_search {
            policy.search_description_limit()
        } else {
            policy.upfront_description_limit()
        };
        let mut spec = tool.spec();
        if spec.description.chars().count() <= limit {
            return tool;
        }
        spec.description = truncate_chars(&spec.description, limit);
        Box::new(CappedDescriptionTool { inner: tool, spec })
    }

    pub(super) fn server_for_tool(&self, name: &str) -> Option<String> {
        if let Some(server) = tool_server(name) {
            return Some(server.to_owned());
        }
        let policy = self.policy.as_ref()?;
        if !policy.sdk_no_prefix {
            return None;
        }
        self.inventory
            .read()
            .expect("MCP servers")
            .entries
            .iter()
            .find_map(|(server, entry)| {
                (entry.definition.sdk() && entry.host_tool(name, policy).is_some())
                    .then(|| server.clone())
            })
    }

    pub(super) fn resolve_model_tool<'a>(&self, name: &'a str) -> Option<ToolResolution<'a>> {
        let server = self.server_for_tool(name)?;
        let policy = self.policy.as_ref()?;
        if policy.mode == PermissionMode::ReadOnly
            || !policy.permits(name)
            || !policy.rules.permits_mcp_tool(name)
        {
            return None;
        }
        let entry = self.get(&server)?;
        if entry.cached.is_some() {
            let spec = entry
                .cached_model_tools(policy)
                .find(|tool| tool.spec.name == name)?
                .spec
                .clone();
            let tool = self.cap_tool_description(
                Box::new(CachedTool {
                    spec,
                    connections: self.clone(),
                    server,
                    entry,
                }),
                true,
            );
            return Some(Box::pin(async move { Some(tool) }));
        }
        let pending_initial = entry.pending.is_some() && entry.initial_connection;
        if !pending_initial && entry.state != "connected" {
            return None;
        }
        let connections = self.clone();
        Some(Box::pin(async move {
            let current = if pending_initial {
                connections
                    .wait_for_connections(TOOL_CONNECTION_WAIT, |registered, current| {
                        registered == server && std::ptr::eq(current, entry.as_ref())
                    })
                    .await;
                let current = connections.get(&server)?;
                if !Arc::ptr_eq(&current.definition, &entry.definition)
                    || !current.initial_connection
                {
                    return None;
                }
                current
            } else {
                entry
            };
            let tool = current.host_tool(name, connections.policy.as_ref()?)?;
            (tool.visible_to("model") && tool.available())
                .then(|| connections.cap_tool_description(Box::new(tool), true))
        }))
    }

    pub(super) fn permits_discovery_tool(&self, name: &str) -> bool {
        self.policy
            .as_ref()
            .is_some_and(|policy| policy.mode != PermissionMode::ReadOnly && policy.permits(name))
    }

    pub(super) fn pending_servers(&self) -> Vec<String> {
        self.inventory
            .read()
            .expect("MCP servers")
            .entries
            .iter()
            .filter(|(name, server)| {
                server.pending.is_some() && server.cached.is_none() && self.visible_server(name)
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    pub(super) fn describe_failed_servers(&self, text: &mut String) {
        let inventory = self.inventory.read().expect("MCP servers");
        let limit = text.len() + 2_000;
        let mut separator = "\nMCP server connection failures:\n- ";
        for (name, server) in &inventory.entries {
            if !matches!(server.presented_state(), "failed" | "needs-auth")
                || !self.visible_server(name)
            {
                continue;
            }
            let name = server.definition.label(name);
            let detail = server.presented_detail();
            let detail = detail.as_deref().unwrap_or("Connection failed");
            let name: String = name
                .chars()
                .filter(|ch| !ch.is_control())
                .take(128)
                .collect();
            let detail: String = detail
                .chars()
                .filter(|ch| !ch.is_control())
                .take(256)
                .collect();
            if text.len() + separator.len() + name.len() + detail.len() + 2 > limit {
                text.push_str("\n- …");
                break;
            }
            text.push_str(separator);
            text.push_str(&name);
            text.push_str(": ");
            text.push_str(&detail);
            separator = "\n- ";
        }
    }

    pub(crate) fn omitted_tool_context(&self, permits: impl Fn(&str) -> bool) -> String {
        let Some(policy) = self.policy.as_ref() else {
            return String::new();
        };
        if policy.mode == PermissionMode::ReadOnly {
            return String::new();
        }
        let inventory = self.inventory.read().expect("MCP servers");
        let mut text = String::new();
        let mut separator =
            "MCP tools unavailable because their definitions could not be loaded:\n- ";
        for control in inventory
            .entries
            .values()
            .filter_map(|entry| entry.control.as_ref())
        {
            for (name, reason) in control.model_tool_omissions() {
                if !permits(&name)
                    || !policy.permits(&name)
                    || !policy.rules.permits_mcp_tool(&name)
                {
                    continue;
                }
                let display: String = name.chars().take(128).collect();
                if text.len() + separator.len() + display.len() + reason.len() + 2 > 2_000 {
                    text.push_str("\n- …");
                    return text;
                }
                text.push_str(separator);
                text.push_str(&display);
                text.push_str(": ");
                text.push_str(reason);
                separator = "\n- ";
            }
        }
        text
    }

    pub(super) fn visible_server(&self, name: &str) -> bool {
        self.policy.as_ref().is_some_and(|policy| {
            let prefix = mcp::qualified_name(name, "");
            !policy.selection.denies(&prefix) && policy.rules.permits_mcp_tool(&prefix)
        })
    }

    pub(super) fn has_pending_tools(&self) -> bool {
        self.inventory
            .read()
            .expect("MCP servers")
            .entries
            .iter()
            .any(|(name, server)| {
                server.pending.is_some() && server.cached.is_none() && self.visible_server(name)
            })
    }

    pub(super) fn model_inventory(&self) -> (Vec<search::Candidate>, Vec<Box<dyn Tool>>) {
        self.model_inventory_with_resources(BTreeMap::new())
    }

    pub(super) fn model_inventory_with_resources(
        &self,
        mut resources: BTreeMap<String, Arc<mcp::Resources>>,
    ) -> (Vec<search::Candidate>, Vec<Box<dyn Tool>>) {
        let Some(policy) = &self.policy else {
            return (Vec::new(), Vec::new());
        };
        if policy.mode == PermissionMode::ReadOnly {
            return (Vec::new(), Vec::new());
        }
        let inventory = self.inventory.read().expect("MCP servers");
        let servers = &inventory.entries;
        let mut candidates = Vec::new();
        for (name, server) in servers {
            if server.cached.is_some() {
                candidates.extend(server.cached_model_tools(policy).map(|tool| {
                    search::Candidate {
                        tool: Box::new(CachedTool {
                            spec: tool.spec.clone(),
                            connections: self.clone(),
                            server: name.clone(),
                            entry: server.clone(),
                        }),
                        upfront: server.loads_upfront(tool.always_load),
                    }
                }));
            } else {
                candidates.extend(
                    server
                        .model_tools(policy)
                        .filter(|tool| tool.available())
                        .map(|tool| {
                            let upfront = server.loads_upfront(tool.always_load());
                            search::Candidate {
                                tool: Box::new(tool),
                                upfront,
                            }
                        }),
                );
            }
        }
        drop(inventory);
        resources.extend(self.model_resources());
        let tools = mcp::resource_tools(resources, &policy.rules, policy.mode, policy.approve)
            .into_iter()
            .filter(|tool| policy.permits(&tool.spec().name))
            .collect();
        (candidates, tools)
    }
}
