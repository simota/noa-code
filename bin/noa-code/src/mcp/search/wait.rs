use std::collections::BTreeSet;

use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec, async_trait};
use serde_json::{Value, json};

use crate::mcp::Connections;

use super::WAIT_NAME;
use super::search_tool::describe_names;

pub(super) struct WaitForServers {
    pub(super) connections: Connections,
    pub(super) pending: Vec<String>,
}

#[async_trait]
impl Tool for WaitForServers {
    fn spec(&self) -> ToolSpec {
        let mut description = "Wait for one or more MCP servers that are still connecting, then continue with their available tools.".to_owned();
        describe_names(
            &mut description,
            " Connecting MCP servers: ",
            self.pending.iter(),
        );
        ToolSpec {
            name: WAIT_NAME.into(),
            description,
            input_schema: json!({
                "type":"object",
                "properties":{"server_names":{"type":"array","items":{"type":"string"},"minItems":1}},
                "required":["server_names"],
                "additionalProperties":false
            }),
        }
    }

    fn available(&self) -> bool {
        self.connections.permits_discovery_tool(WAIT_NAME)
    }

    fn interruptible(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        let Some(names) = input
            .as_object()
            .filter(|fields| fields.len() == 1)
            .and_then(|fields| fields.get("server_names"))
            .and_then(Value::as_array)
            .filter(|names| !names.is_empty())
            .and_then(|names| {
                names
                    .iter()
                    .map(|name| name.as_str().filter(|name| crate::mcp::server_name(name)))
                    .collect::<Option<BTreeSet<_>>>()
            })
        else {
            return ToolOutput::rejected(
                "server_names must be a non-empty array of MCP server names",
            );
        };
        self.connections
            .wait_for_connections(crate::mcp::TOOL_CONNECTION_WAIT, |name, entry| {
                entry.cached.is_none()
                    && names.contains(name)
                    && self.connections.visible_server(name)
            })
            .await;
        let servers: serde_json::Map<String, Value> = {
            let inventory = self.connections.inventory.read().expect("MCP servers");
            names
                .into_iter()
                .map(|name| {
                    let entry = inventory
                        .entries
                        .get(name)
                        .filter(|_| self.connections.visible_server(name));
                    let status = entry.map_or("not_found", |entry| entry.presented_state());
                    let mut tools = Vec::new();
                    if let (Some(entry), Some(policy)) = (entry, &self.connections.policy) {
                        tools.extend(
                            entry
                                .model_tools(policy)
                                .filter(|tool| tool.available())
                                .map(|tool| tool.name().to_owned()),
                        );
                        tools.sort_unstable();
                        tools.extend(
                            entry
                                .cached_model_tools(policy)
                                .map(|tool| tool.spec.name.clone()),
                        );
                    }
                    (name.to_owned(), json!({"status":status, "tools":tools}))
                })
                .collect()
        };
        let report = json!({"servers":servers});
        ToolOutput::ok(report.to_string()).with_response(report)
    }
}
