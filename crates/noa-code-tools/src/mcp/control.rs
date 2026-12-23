use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering as AtomicOrdering;

use noa_code_core::ToolOutput;
use serde_json::Value;
use tokio::sync::watch;

use super::inventory::model_name_warning;
use super::{
    CallFailure, InventoryVersions, McpTool, Prompt, Resources, RunningTool, Server, ServerTask,
    Skill, TaskMode, ToolPolicy, output, qualified_name, tasks,
};
use crate::{Approval, PermissionMode, PermissionRules, permissions::Access};

pub struct ConnectionControl(pub(super) Arc<Server>);

#[derive(Clone)]
pub struct RecoveryStatus {
    pub state: &'static str,
    pub detail: String,
}

impl ConnectionControl {
    pub fn task_identity(&self) -> Option<u64> {
        self.0.task_identity()
    }

    pub fn supports_task_resume(&self) -> Option<bool> {
        self.0
            .connection
            .try_lock()
            .ok()?
            .as_ref()
            .map(|connection| connection.modern)
    }

    pub async fn resume_task(&self, task: &ServerTask, call: RunningTool) -> ToolOutput {
        if task.server != self.0.name
            || task.connection.is_none()
            || task.connection != self.task_identity()
            || !tasks::valid_task_id(&task.id)
        {
            return ToolOutput::error("Saved MCP task does not match the current server");
        }
        RunningTool::scope(call, async {
            tasks::track(
                &self.0,
                &task.id,
                TaskMode::Background,
                tokio::time::Instant::now(),
            )
            .await
            .map_or_else(CallFailure::into_output, |value| {
                output::ResultLimits::current(None).tool(value, true)
            })
        })
        .await
    }

    pub fn closed(&self) -> bool {
        self.0.closed()
    }

    pub fn inventory_updates(&self) -> watch::Receiver<InventoryVersions> {
        self.0.inventory_updates.subscribe()
    }

    pub fn recovery_status(&self) -> Option<RecoveryStatus> {
        self.0.recovery.read().expect("MCP recovery status").clone()
    }

    pub fn server_info(&self) -> Option<Value> {
        self.0.info.read().expect("MCP server information").clone()
    }

    pub fn instructions(&self) -> Option<(Arc<str>, bool)> {
        if !self.0.online() {
            return None;
        }
        let instructions = self
            .0
            .instructions
            .read()
            .expect("MCP server instructions")
            .upgrade()?;
        (!instructions.disconnected.load(AtomicOrdering::Relaxed))
            .then(|| (instructions.text.clone(), instructions.channel))
    }

    pub fn prompts(&self, rules: &PermissionRules) -> Vec<Prompt> {
        if !self.0.online() {
            return Vec::new();
        }
        let prompts = self.0.prompts.read().expect("MCP prompt inventory");
        let mut prompts: Vec<_> = prompts
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|definition| {
                rules.mcp_rule(&qualified_name(&self.0.name, &definition.name))
                    != Some(Access::Deny)
            })
            .map(|definition| self.0.prompt(definition))
            .collect();
        prompts.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        prompts
    }

    pub fn skills(&self) -> Vec<Skill> {
        Skill::inventory(&self.0)
    }

    pub fn supports_skill_uri(&self) -> bool {
        self.0.online()
            && self.0.observe_skills.is_some()
            && self.0.supports_skills.load(AtomicOrdering::Relaxed)
    }

    pub async fn skill_by_uri(
        &self,
        uri: &str,
        rules: &PermissionRules,
        command: &str,
        arguments: &str,
    ) -> io::Result<Skill> {
        if !self.supports_skill_uri() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "MCP server does not support skill lookup",
            ));
        }
        Skill::by_uri(&self.0, uri, rules, command, arguments).await
    }

    pub fn resources(&self) -> Option<Resources> {
        (self.0.online()
            && self
                .0
                .resources
                .read()
                .expect("MCP resource inventory")
                .is_some())
        .then(|| Resources::new(&self.0.name, self.0.clone()))
    }

    pub fn inventory_errors(&self) -> Vec<String> {
        let mut errors = {
            let tools = self.0.tools.read().expect("MCP tool inventory");
            tools
                .omissions
                .iter()
                .map(|(name, omission)| format!("MCP tool {name} omitted: {}", omission.reason))
                .chain(
                    tools
                        .entries
                        .iter()
                        .filter_map(|tool| model_name_warning(&tool.spec.name)),
                )
                .collect::<Vec<_>>()
        };
        if let Err(error) = &*self.0.skills.read().expect("MCP skill inventory") {
            errors.push(format!("Unable to list MCP skills: {error}"));
        }
        if let Err(error) = &*self.0.prompts.read().expect("MCP prompt inventory") {
            errors.push(format!("Unable to list MCP prompts: {error}"));
        }
        if let Some(Err(error)) = &*self.0.resources.read().expect("MCP resource inventory") {
            errors.push(format!("Unable to list MCP resources: {error}"));
        }
        errors
    }

    pub fn model_tool_omissions(&self) -> Vec<(String, &'static str)> {
        let prefix = qualified_name(&self.0.name, "");
        let omit_prefix = self.0.connector.omit_tool_prefix();
        self.0
            .tools
            .read()
            .expect("MCP tool inventory")
            .omissions
            .iter()
            .filter(|(name, omission)| {
                let remote = if omit_prefix {
                    name.as_str()
                } else {
                    name.strip_prefix(&prefix).expect("qualified MCP tool name")
                };
                omission.model_visible
                    && !matches!(self.0.connector.tool_policy(remote), ToolPolicy::Deny)
            })
            .map(|(name, omission)| (name.clone(), omission.reason))
            .collect()
    }

    pub fn callable_tool(
        &self,
        name: &str,
        rules: &Arc<PermissionRules>,
        mode: PermissionMode,
        approve: Approval,
    ) -> Option<McpTool> {
        if !self.0.online() {
            return None;
        }
        let tools = self.0.tools.read().expect("MCP tool inventory");
        let tool = tools.entries.iter().find(|tool| tool.spec.name == name)?;
        (rules.mcp_rule(name) != Some(Access::Deny))
            .then(|| self.0.callable(tool, rules, mode, approve))
    }

    pub fn callable_tools(
        &self,
        rules: &Arc<PermissionRules>,
        mode: PermissionMode,
        approve: Approval,
    ) -> Vec<McpTool> {
        if !self.0.online() {
            return Vec::new();
        }
        self.0
            .tools
            .read()
            .expect("MCP tool inventory")
            .entries
            .iter()
            .filter(|tool| rules.mcp_rule(&tool.spec.name) != Some(Access::Deny))
            .map(|tool| self.0.callable(tool, rules, mode, approve))
            .collect()
    }

    pub fn discovery_tools(&self) -> Vec<Value> {
        self.0
            .tools
            .read()
            .expect("MCP tool inventory")
            .entries
            .iter()
            .map(|tool| tool.discovery_record())
            .collect()
    }

    pub fn needs_authentication(&self) -> bool {
        self.0.needs_authentication.load(AtomicOrdering::Relaxed)
    }

    pub fn disconnect(&self) {
        self.0.closed.send_replace(true);
        self.0.list_changes.send_modify(|_| {});
        self.0.inventory_updates.send_modify(|_| {});
        if let Ok(mut connection) = self.0.connection.try_lock() {
            connection.take();
        } else {
            let server = self.0.clone();
            tokio::spawn(async move {
                server.connection.lock().await.take();
            });
        }
    }
}
