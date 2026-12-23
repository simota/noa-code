use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use noa_code_tools::mcp;
use serde_json::Value;

use super::server_names::split_server_reference;
use super::{Connections, TOOL_CONNECTION_WAIT};

impl Connections {
    pub(super) fn model_resources(&self) -> BTreeMap<String, Arc<mcp::Resources>> {
        let Some(policy) = &self.policy else {
            return BTreeMap::new();
        };
        self.inventory
            .read()
            .expect("MCP servers")
            .entries
            .iter()
            .filter_map(|(name, server)| {
                (!policy
                    .selection
                    .denies(&mcp::qualified_name(name, "resources")))
                .then(|| {
                    server
                        .resources(&self.held_skills)
                        .map(|resources| (name.clone(), resources))
                })
                .flatten()
            })
            .collect()
    }

    pub fn resource_mentions(&self) -> Vec<String> {
        let Some(policy) = &self.policy else {
            return Vec::new();
        };
        let inventory = self.inventory.read().expect("MCP servers");
        let mut mentions = Vec::new();
        for (name, server) in &inventory.entries {
            if let Some(resources) = server.resources(&self.held_skills)
                && resources.permits_attachment(&policy.rules)
                && let Ok(entries) = resources.entries()
            {
                let label = server.definition.label(name);
                mentions.extend(entries.iter().filter_map(|entry| {
                    entry["uri"].as_str().map(|uri| format!("@{label}:{uri}"))
                }));
            }
        }
        mentions
    }

    pub async fn attach_resources(&self, task: &mut crate::tui::Task) {
        let Some(policy) = &self.policy else {
            return;
        };
        let mut seen = BTreeSet::new();
        let mut attachments = Vec::new();
        for word in task.attachment_text().split_whitespace() {
            let Some((name, uri)) = word
                .trim_start_matches(['\'', '"', '(', '[', '`'])
                .strip_prefix('@')
                .and_then(split_server_reference)
            else {
                continue;
            };
            self.wait_for_connections(TOOL_CONNECTION_WAIT, |registered, entry| {
                entry.cached.is_none()
                    && (registered == name || entry.definition.label(registered) == name)
            })
            .await;
            let Some(server) = self.entry_for_use(name, TOOL_CONNECTION_WAIT).await else {
                continue;
            };
            let Some(resources) = server.resources(&self.held_skills) else {
                continue;
            };
            let listed = resources.entries().unwrap_or_default();
            let uri = if listed.iter().any(|entry| entry["uri"] == uri) {
                uri
            } else {
                uri.trim_end_matches(['.', ',', ')', ']', '\'', '"', '`'])
            };
            if !resources.permits_attachment(&policy.rules)
                || !mcp::valid_resource_uri(uri)
                || !seen.insert((name, uri))
            {
                continue;
            }
            match resources.attachment(uri).await {
                Ok(blocks) => attachments.extend(blocks),
                Err(error) => {
                    let notice = format!("Cannot attach MCP resource @{name}:{uri}: {error}");
                    eprintln!("{}", crate::tui::safe_text(&notice));
                    attachments.push(noa_code_core::Block::Text(notice));
                }
            }
        }
        task.attach_resources(attachments);
    }

    pub async fn read_resource(&self, request: &Value) -> Result<Value, String> {
        let server = request["serverName"]
            .as_str()
            .ok_or("mcp_read_resource: serverName must be a string")?;
        let uri = request["uri"]
            .as_str()
            .ok_or("mcp_read_resource: uri must be a string")?;
        if !uri.starts_with("ui://") {
            return Err("mcp_read_resource: uri must use the ui:// scheme".into());
        }
        let entry = self
            .entry_for_use(server, TOOL_CONNECTION_WAIT)
            .await
            .ok_or_else(|| format!("Server not found: {server}"))?;
        if entry.presented_state() != "connected" {
            return Err(format!(
                "MCP server {server} is not connected (status: {})",
                entry.presented_state()
            ));
        }
        if entry.definition.sdk() {
            return Err("mcp_read_resource does not support SDK MCP servers: the caller hosts them and can read them directly".into());
        }
        let resources = entry
            .resources(&self.held_skills)
            .filter(|resources| {
                self.policy.as_ref().is_some_and(|policy| {
                    resources.permits_attachment(&policy.rules)
                        && !policy.selection.denies(mcp::READ_RESOURCE)
                        && !policy
                            .selection
                            .denies(&mcp::qualified_name(server, "resources"))
                })
            })
            .ok_or_else(|| format!("MCP resource access is unavailable for server: {server}"))?;
        resources
            .read_ui(uri)
            .await
            .map_err(|error| error.to_string())
    }
}
