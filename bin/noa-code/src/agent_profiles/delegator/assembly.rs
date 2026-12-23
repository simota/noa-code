use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use noa_code_agent::{
    Agent, FallbackModel, PlanningClient, SessionAgent, SessionConfig, SharedTool,
};
use noa_code_core::{ModelClient, Tool, ToolContext};
use noa_code_tools::{AgentDefinition, ClaudePermissionMode, WorktreePaths};

use crate::providers::ClientCompaction;
use crate::tool_selection::Selection;
use crate::{background_tasks, mcp, runtime};

use super::super::profile_context::agent_profile_context;
use super::super::store::McpProfile;
use super::super::teammate_tools::{TeammatePlanTool, teammate_tool};
use super::{DelegationScope, Delegator};

impl Delegator {
    pub(super) fn teammate_scoped(
        &self,
        inherited: Vec<SharedTool>,
        teammate: bool,
    ) -> (Vec<SharedTool>, Vec<Box<dyn Tool>>) {
        let rules = &self.settings.permissions;
        let inherited: Vec<_> = inherited
            .into_iter()
            .map(|tool| {
                if teammate {
                    teammate_tool(tool, rules)
                } else {
                    tool
                }
            })
            .collect();
        let tools = inherited
            .iter()
            .map(|tool| Box::new(tool.clone()) as Box<dyn Tool>)
            .collect();
        (inherited, tools)
    }

    pub(super) fn plan_tool(&self, job: &background_tasks::Job, can_send: bool) -> Box<dyn Tool> {
        Box::new(TeammatePlanTool {
            job: job.clone(),
            tasks: self.background.clone(),
            rules: self.settings.permissions.clone(),
            can_send,
        })
    }

    pub(super) fn push_agent_tool(
        self: &Arc<Self>,
        tools: &mut Vec<Box<dyn Tool>>,
        child_scope: DelegationScope,
        teammate: bool,
    ) {
        self.bind_context_tool(tools, &child_scope, None);
        let delegate = self.tool(child_scope);
        if teammate {
            tools.push(Box::new(teammate_tool(
                SharedTool::from(delegate),
                &self.settings.permissions,
            )));
        } else {
            tools.push(delegate);
        }
    }

    pub(super) fn subagent(
        &self,
        client: Box<dyn ModelClient>,
        tools: Vec<Box<dyn Tool>>,
        system: String,
        worktree: Option<&WorktreePaths>,
        cwd: PathBuf,
        max_turns: usize,
    ) -> Agent {
        Agent {
            client,
            fallback: None,
            tools: tools
                .into_iter()
                .map(crate::tool_selection::with_skill_availability)
                .collect(),
            system,
            system_update: self.subagent_system_update(),
            file_instructions: self.instructions_for(worktree),
            cx: ToolContext { cwd },
            additional_directories: self.settings.permissions.additional_directories(),
            max_turns: max_turns.min(self.max_turns),
            retry: runtime::retry(),
        }
    }

    pub(super) fn scope_mcp_tools(
        &self,
        connections: &mcp::ProfileConnections,
        definition: &AgentDefinition,
        isolated: bool,
        selection: &Selection,
        teammate: bool,
        tools: &mut Vec<Box<dyn Tool>>,
    ) -> Option<McpProfile> {
        let parent = self.mcp.as_ref().filter(|_| !isolated);
        let scoped: Vec<_> = connections
            .model_tools(parent)
            .into_iter()
            .filter(|tool| selection.permits(&tool.spec().name))
            .collect();
        let names: BTreeSet<_> = scoped.iter().map(|tool| tool.spec().name).collect();
        tools.retain(|tool| !names.contains(&tool.spec().name));
        if teammate {
            tools.extend(scoped.into_iter().map(|tool| {
                Box::new(teammate_tool(
                    SharedTool::from(tool),
                    &self.settings.permissions,
                )) as Box<dyn Tool>
            }));
            None
        } else {
            tools.extend(scoped);
            McpProfile::new(definition, connections.server_names(), names)
        }
    }

    pub(super) fn subagent_system(
        &self,
        definition: &AgentDefinition,
        teammate: bool,
        split_pane: bool,
        isolated: bool,
        job: Option<&background_tasks::Job>,
        usage_skill: Option<String>,
    ) -> (String, Option<u32>, Vec<String>) {
        let (mut system, auto_compact_window) =
            agent_profile_context(definition, teammate, split_pane);
        if !definition.omit_claude_md {
            let update = self.system_update.read().expect("system prompt update");
            system.push_str(
                update
                    .primary
                    .as_deref()
                    .unwrap_or(&self.primary_instructions),
            );
            system.push_str(&update.additional);
        }
        if isolated {
            system.push_str("\n\nRun this task inside the isolated Git worktree shown as the working directory. Report the files changed there.");
        }
        let mut loaded_usage_skills = usage_skill.into_iter().collect::<Vec<_>>();
        if let Some(job) = job.filter(|job| job.is_teammate()) {
            system.push_str("\n\nYou are a member of the main session's agent team. Coordinate with the team lead (SendMessage recipient: team-lead) or with teammates by name.");
            system.push_str(&format!(
                "\nYour teammate name is {:?}. When the Task tools are available and you have no assigned work, use TaskList to find an unassigned, unblocked task and TaskUpdate to claim it with your name as owner. Wait for direction when you have no work to take on.",
                job.teammate_name()
            ));
            system.push_str("\nWhen ExitPlanMode is available, inspect the workspace without making changes, submit your plan with that tool, and await approval before implementation.");
        } else {
            crate::append_prompt(
                &mut system,
                &self
                    .context_files
                    .preload_skills_recording(&definition.skills, |name| {
                        loaded_usage_skills.push(name.to_owned());
                    }),
            );
        }
        crate::append_prompt(&mut system, &self.appendix);
        (system, auto_compact_window, loaded_usage_skills)
    }

    pub(super) fn saved_config(
        &self,
        agent: &Agent,
        model: String,
        effort: String,
        plan: bool,
        compaction: ClientCompaction,
        kind: &str,
    ) -> SessionConfig {
        SessionConfig {
            cwd: agent.cx.cwd.clone(),
            provider: self.backend.name().into(),
            model,
            effort,
            permissions: if plan {
                ClaudePermissionMode::Plan.name()
            } else {
                self.settings
                    .permissions
                    .active_mode()
                    .map_or(self.permissions.name(), ClaudePermissionMode::name)
            }
            .into(),
            compaction: compaction != ClientCompaction::Off,
            system: agent.system.clone(),
            agent: Some(SessionAgent {
                name: kind.to_owned(),
                tools: Some(agent.tools.iter().map(|tool| tool.spec().name).collect()),
                disallowed_tools: Vec::new(),
            }),
        }
    }

    pub(super) fn fork_agent(
        &self,
        (model, client): (String, Box<dyn ModelClient>),
        tools: Vec<Box<dyn Tool>>,
        system: String,
        cwd: PathBuf,
        max_turns: usize,
    ) -> Agent {
        Agent {
            client: Box::new(PlanningClient::new(
                FallbackModel { model, client },
                None,
                || false,
            )),
            fallback: None,
            tools,
            system,
            system_update: Default::default(),
            file_instructions: self.file_instructions.clone(),
            cx: ToolContext { cwd },
            additional_directories: self.settings.permissions.additional_directories(),
            max_turns: max_turns.min(self.max_turns),
            retry: runtime::retry(),
        }
    }
}
