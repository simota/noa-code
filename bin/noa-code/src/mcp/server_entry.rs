use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::Arc;

use noa_code_tools::mcp;
use serde_json::Value;
use tokio::sync::Notify;

use super::cache;
use super::connection_policy::ConnectionPolicy;
use super::definition::{Definition, ProjectBlock};

#[derive(Default)]
pub(super) struct Inventory {
    pub(super) entries: BTreeMap<String, Arc<ServerEntry>>,
    pub(super) disabled: BTreeSet<String>,
}

impl Inventory {
    pub(super) fn key<'a>(&'a self, name: &str) -> Option<&'a str> {
        self.entries
            .get_key_value(name)
            .map(|(key, _)| key.as_str())
            .or_else(|| {
                name.starts_with("plugin:").then_some(())?;
                self.entries.iter().find_map(|(id, entry)| {
                    (entry.definition.label(id) == name).then_some(id.as_str())
                })
            })
    }
}

pub(super) struct ServerEntry {
    pub(super) state: &'static str,
    pub(super) definition: Arc<Definition>,
    pub(super) detail: Option<String>,
    pub(super) control: Option<mcp::ConnectionControl>,
    pub(super) pending: Option<Arc<Notify>>,
    pub(super) cached: Option<Arc<cache::Hit>>,
    pub(super) initial_connection: bool,
    pub(super) project_block: Option<ProjectBlock>,
}

pub(super) const NO_MCP_URL: &str = "No URL configured for this server";

impl ServerEntry {
    pub(super) fn presented_state(&self) -> &'static str {
        if self.state != "disabled" && self.definition.url_placeholder() {
            "not configured"
        } else {
            self.sdk_state()
        }
    }

    pub(super) fn sdk_state(&self) -> &'static str {
        if let Some(status) = self
            .control
            .as_ref()
            .and_then(mcp::ConnectionControl::recovery_status)
        {
            status.state
        } else if self
            .control
            .as_ref()
            .is_some_and(mcp::ConnectionControl::needs_authentication)
        {
            "needs-auth"
        } else {
            self.state
        }
    }

    pub(super) fn presented_detail(&self) -> Option<std::borrow::Cow<'_, str>> {
        if let Some(status) = self
            .control
            .as_ref()
            .and_then(mcp::ConnectionControl::recovery_status)
        {
            Some(status.detail.into())
        } else if self.state == "connected" && self.presented_state() == "needs-auth" {
            Some("MCP server rejected the refreshed headersHelper credential".into())
        } else if let Some(control) = &self.control {
            let errors = control.inventory_errors();
            (!errors.is_empty()).then(|| errors.join(" · ").into())
        } else if self.presented_state() == "not configured" {
            Some(NO_MCP_URL.into())
        } else {
            self.detail.as_deref().map(Into::into)
        }
    }

    pub(super) fn resources(&self, held: &mcp::HeldSkills) -> Option<Arc<mcp::Resources>> {
        let resources = self.control.as_ref()?.resources()?;
        Some(Arc::new(resources.with_held_skills(held)))
    }

    pub(super) fn prompts(&self, policy: &ConnectionPolicy) -> Vec<mcp::Prompt> {
        self.control
            .as_ref()
            .map_or_else(Vec::new, |control| control.prompts(&policy.rules))
    }

    pub(super) fn skills(&self) -> Vec<mcp::Skill> {
        self.control
            .as_ref()
            .map_or_else(Vec::new, mcp::ConnectionControl::skills)
    }

    pub(super) fn disabled(
        definition: Arc<Definition>,
        project_block: Option<ProjectBlock>,
    ) -> Self {
        let detail = project_block.map_or("Disabled in this project", ProjectBlock::reason);
        let mut entry = Self::unavailable(definition, "disabled", Some(detail.into()));
        entry.project_block = project_block;
        entry
    }

    pub(super) fn unavailable(
        definition: Arc<Definition>,
        state: &'static str,
        detail: Option<String>,
    ) -> Self {
        Self {
            state,
            definition,
            detail,
            control: None,
            pending: None,
            cached: None,
            initial_connection: false,
            project_block: None,
        }
    }

    pub(super) fn from_cache(
        definition: Arc<Definition>,
        hit: Arc<cache::Hit>,
        policy: &ConnectionPolicy,
    ) -> Self {
        let age = if hit.age_secs < 60 {
            format!("{}s", hit.age_secs)
        } else if hit.age_secs < 3600 {
            format!("{}m", hit.age_secs / 60)
        } else {
            format!("{}h", hit.age_secs / 3600)
        };
        let count = hit
            .tools
            .iter()
            .filter(|tool| {
                policy.permits(&tool.spec.name) && policy.rules.permits_mcp_tool(&tool.spec.name)
            })
            .count();
        let unit = if count == 1 { "tool" } else { "tools" };
        let detail = format!("{age} ago · connects on first use · {count} {unit}");
        let mut entry = Self::unavailable(definition, "cached", Some(detail));
        entry.cached = Some(hit);
        entry.initial_connection = true;
        entry
    }

    pub(super) fn retire(&self) {
        if let Some(control) = &self.control {
            control.disconnect();
        }
        if let Some(pending) = &self.pending {
            pending.notify_one();
        }
    }

    pub(super) fn host_tool(&self, name: &str, policy: &ConnectionPolicy) -> Option<mcp::McpTool> {
        if !policy.permits(name) {
            return None;
        }
        self.control
            .as_ref()?
            .callable_tool(name, &policy.rules, policy.mode, policy.approve)
    }

    pub(super) fn host_tools(
        &self,
        policy: &ConnectionPolicy,
    ) -> impl Iterator<Item = mcp::McpTool> {
        self.control
            .as_ref()
            .map(|control| control.callable_tools(&policy.rules, policy.mode, policy.approve))
            .unwrap_or_default()
            .into_iter()
            .filter(|tool| policy.permits(tool.name()))
    }

    pub(super) fn tool_status(&self, policy: &ConnectionPolicy) -> Vec<Value> {
        if let Some(hit) = &self.cached {
            hit.tools
                .iter()
                .filter(|tool| {
                    policy.permits(&tool.spec.name)
                        && policy.rules.permits_mcp_tool(&tool.spec.name)
                })
                .map(|tool| tool.status.clone())
                .collect()
        } else {
            self.host_tools(policy)
                .map(|tool| tool.status().clone())
                .collect()
        }
    }

    pub(super) fn model_tools(
        &self,
        policy: &ConnectionPolicy,
    ) -> impl Iterator<Item = mcp::McpTool> {
        self.host_tools(policy)
            .filter(|tool| tool.visible_to("model"))
    }

    pub(super) fn cached_model_tools<'a>(
        &'a self,
        policy: &'a ConnectionPolicy,
    ) -> impl Iterator<Item = &'a cache::ToolDefinition> {
        self.cached
            .iter()
            .flat_map(|hit| &hit.tools)
            .filter(|tool| tool.visible_to("model") && policy.permits_cached(&tool.spec.name))
    }

    pub(super) fn loads_upfront(&self, always_load: Option<bool>) -> bool {
        match self.definition.value["alwaysLoad"].as_bool() {
            Some(false) => false,
            Some(true) => {
                !matches!(self.definition.source, "dynamic" | "plugin")
                    || always_load != Some(false)
            }
            None => always_load == Some(true),
        }
    }

    pub(super) fn append_detail(&self, label: &mut String) {
        if let Some(detail) = self.presented_detail() {
            label.push_str(" · ");
            label.push_str(&crate::tui::safe_text(&detail.replace(['\n', '\t'], " ")));
        }
    }

    pub(super) fn show_inventory(
        server: &str,
        rich: bool,
        tools: Vec<Value>,
        prompts: Vec<mcp::Prompt>,
    ) -> io::Result<()> {
        let tools = tools.iter().filter_map(|tool| {
            Some((
                tool["name"].as_str()?.to_owned(),
                tool["description"].as_str(),
            ))
        });
        let prompts = prompts.iter().map(|prompt| {
            (
                format!("/{server}:{}", prompt.name),
                prompt.description.as_deref(),
            )
        });
        let rows: Vec<_> = tools
            .chain(prompts)
            .map(|(mut name, description)| {
                if let Some(description) = description {
                    name.push_str(" · ");
                    name.push_str(&crate::tui::safe_text(
                        &description.replace(['\n', '\t'], " "),
                    ));
                }
                name
            })
            .collect();
        if rich {
            let options: Vec<_> = rows.iter().map(|entry| (entry.as_str(), false)).collect();
            crate::tui::select_menu_item(
                &format!("{server} · Tools and prompts · Esc goes back"),
                &options,
                false,
            )?;
        } else {
            println!("{server} · Tools and prompts");
            for row in rows {
                println!("  {row}");
            }
        }
        Ok(())
    }
}
