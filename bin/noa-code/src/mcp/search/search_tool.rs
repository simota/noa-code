use std::collections::BTreeSet;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSearchCatalog, ToolSpec, async_trait};
use serde_json::{Value, json};

use crate::mcp::Connections;

use super::NAME;
use super::query::Query;

pub(super) struct Search {
    pub(super) connections: Connections,
    pub(super) opened: Arc<RwLock<BTreeSet<String>>>,
    pub(super) definitions: Vec<ToolSpec>,
    pub(super) pending: Vec<String>,
    pub(super) failures: String,
}

#[async_trait]
impl Tool for Search {
    fn spec(&self) -> ToolSpec {
        let mut description = "Find and load MCP tools. Use select: with comma-separated exact tool names, or keywords. Prefix a keyword with + to require it in the tool name.".to_owned();
        description.push_str(&self.failures);
        describe_names(
            &mut description,
            "\nConnecting MCP servers: ",
            self.pending.iter(),
        );
        describe_names(
            &mut description,
            "\nDeferred tools: ",
            self.definitions.iter().map(|tool| &tool.name),
        );
        ToolSpec {
            name: NAME.into(),
            description,
            input_schema: json!({
                "type":"object",
                "properties":{"query":{"type":"string"}, "max_results":{"type":"integer","minimum":1,"default":5}},
                "required":["query"],
                "additionalProperties":false
            }),
        }
    }

    fn tool_search_catalog(&self) -> Option<ToolSearchCatalog<'_>> {
        (!self.definitions.is_empty()).then_some(ToolSearchCatalog {
            search_name: NAME,
            definitions: &self.definitions,
        })
    }

    fn available(&self) -> bool {
        self.connections.permits_discovery_tool(NAME)
    }

    fn interruptible(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        let Some(fields) = input.as_object().filter(|fields| {
            fields
                .keys()
                .all(|key| matches!(key.as_str(), "query" | "max_results"))
        }) else {
            return ToolOutput::rejected("Expected an object with query and optional max_results.");
        };
        let Some(query_text) = fields.get("query").and_then(Value::as_str) else {
            return ToolOutput::rejected("query must be a string");
        };
        let query = match Query::parse(query_text) {
            Ok(query) => query,
            Err(error) => return ToolOutput::rejected(error),
        };
        let limit = match fields.get("max_results") {
            Some(limit) => match limit
                .as_u64()
                .and_then(|limit| usize::try_from(limit).ok())
                .filter(|limit| *limit > 0)
            {
                Some(limit) => limit,
                None => return ToolOutput::rejected("max_results must be a positive integer"),
            },
            None => 5,
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let found = loop {
            let change = self.connections.changes.notified();
            tokio::pin!(change);
            change.as_mut().enable();
            let pending = self.connections.has_pending_tools();
            let specs = self
                .connections
                .model_inventory()
                .0
                .into_iter()
                .filter(|candidate| !candidate.upfront)
                .map(|candidate| candidate.tool.spec())
                .collect();
            let found = query.select(specs, limit);
            if !found.is_empty()
                || !pending
                || tokio::time::timeout_at(deadline, change).await.is_err()
            {
                break found;
            }
        };
        self.opened
            .write()
            .expect("loaded MCP tools")
            .extend(found.iter().cloned());
        let response = json!({"query":query_text, "matches":found});
        let content = if found.is_empty() {
            let mut content = "No matching deferred tools found.".to_owned();
            self.connections.describe_failed_servers(&mut content);
            content
        } else {
            response.to_string()
        };
        ToolOutput::ok(content).with_response(response)
    }
}

pub(super) fn describe_names<'a>(
    description: &mut String,
    label: &str,
    names: impl Iterator<Item = &'a String>,
) {
    let mut separator = label;
    for name in names {
        if description.len() + separator.len() + name.len() > 4_000 {
            description.push('…');
            break;
        }
        description.push_str(separator);
        description.push_str(name);
        separator = ", ";
    }
}
