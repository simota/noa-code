use std::collections::BTreeMap;
use std::sync::Arc;

use noa_code_agent::{Delegate, Delegation, SharedTool, TeamMessageRole};
use noa_code_core::Tool;

use crate::providers::Backend;

use super::super::catalog::Definitions;
use super::super::followups::Followups;
use super::super::skill_runner::SkillRunner;
use super::{DelegationScope, Delegator};

impl Delegator {
    #[cfg(test)]
    pub(crate) fn attach(
        self,
        tools: &mut Vec<Box<dyn Tool>>,
        without_plan: Vec<Box<dyn Tool>>,
        followups: Option<Followups>,
    ) -> SkillRunner {
        self.attach_with_mcp_skills(tools, without_plan, followups, None)
    }

    pub(crate) fn attach_with_mcp_skills(
        self,
        tools: &mut Vec<Box<dyn Tool>>,
        without_plan: Vec<Box<dyn Tool>>,
        followups: Option<Followups>,
        mcp_skills: Option<Arc<dyn noa_code_tools::mcp::SkillSource>>,
    ) -> SkillRunner {
        let mut shared = Vec::new();
        let mut without_plan: BTreeMap<_, _> = without_plan
            .into_iter()
            .map(|tool| (tool.spec().name, tool))
            .collect();
        for tool in std::mem::take(tools) {
            let name = tool.spec().name;
            if matches!(
                name.as_str(),
                "Agent"
                    | "Workflow"
                    | "explore"
                    | "ask_user"
                    | noa_code_tools::AskUserQuestion::NAME
                    | "EnterPlanMode"
                    | "ExitPlanMode"
            ) {
                tools.push(tool);
            } else if let Some(delegated) = without_plan.remove(&name) {
                shared.push(SharedTool::from(delegated));
                tools.push(tool);
            } else {
                let tool = SharedTool::from(tool);
                shared.push(tool.clone());
                tools.push(Box::new(tool));
            }
        }
        let remaining = self.settings.subagent_depth();
        let scope = DelegationScope {
            tools: shared.into(),
            model: None,
            remaining,
            worktree: None,
            can_send: followups.is_some(),
            followups,
            interrupt: None,
            ancestors: Vec::new(),
            plan: false,
        };
        let delegator = Arc::new(self);
        let skill_runner = delegator.bind_context_tool(tools, &scope, mcp_skills);
        if scope.can_send {
            let team_role = delegator
                .can_launch_teammates(&scope)
                .then_some(TeamMessageRole::Lead);
            tools.push(delegator.message_tool(scope.clone(), team_role, None));
        }
        tools.push(delegator.tool(scope));
        skill_runner
    }

    pub(in crate::agent_profiles) fn bind_context_tool(
        self: &Arc<Self>,
        tools: &mut [Box<dyn Tool>],
        scope: &DelegationScope,
        mcp_skills: Option<Arc<dyn noa_code_tools::mcp::SkillSource>>,
    ) -> SkillRunner {
        let runner = SkillRunner {
            delegator: self.clone(),
            scope: scope.clone(),
        };
        let binding = runner.clone();
        let context = self
            .context_files
            .clone()
            .with_fork_handler(move |skill, cwd| {
                let binding = binding.clone();
                Box::pin(async move { binding.run(skill, cwd).await })
            });
        for tool in tools {
            match tool.spec().name.as_str() {
                "project_context" => *tool = Box::new(context.clone()),
                "Skill" => {
                    *tool = match &mcp_skills {
                        Some(source) => context.skill_tool_with_mcp(source.clone()),
                        None => context.skill_tool(),
                    };
                }
                _ => {}
            }
        }
        runner
    }

    pub(in crate::agent_profiles) fn tool(
        self: &Arc<Self>,
        scope: DelegationScope,
    ) -> Box<dyn Tool> {
        let availability = self.clone();
        let types = self.clone();
        let delegator = self.clone();
        let team_mode = self.can_launch_teammates(&scope);
        let offers_fork = scope.model.is_none() && self.settings.model_forks_enabled();
        Box::new(
            Delegate::with_catalog(
                move || {
                    let definitions = availability.refresh_profiles();
                    offers_fork && availability.permits_agent("fork")
                        || definitions.keys().any(|name| name != "fork" && availability.permits_agent(name))
                },
                move || {
                    let definitions = types.catalog.known();
                    let mut descriptions = definitions
                        .iter()
                        .filter(|(name, _)| name.as_str() != "fork" && types.permits_agent(name))
                        .map(|(name, definition)| {
                            format!("- {name}: {}", definition.description.trim())
                        })
                        .collect::<Vec<_>>();
                    if offers_fork && types.permits_agent("fork") {
                        descriptions.push("- fork: Run in the background with the current conversation, system prompt, and model.".into());
                    }
                    let default_agent = definitions.contains_key("general-purpose")
                        && types.permits_agent("general-purpose");
                    (descriptions.join("\n"), default_agent)
                },
                self.backend != Backend::Anthropic || !self.settings.forces_subagent_model(),
                move |task, cwd| {
                    let delegator = delegator.clone();
                    let scope = scope.clone();
                    Box::pin(noa_code_tools::checkpoints::with_checkpoint(
                        None,
                        async move { delegator.launch(task, cwd, scope, None, None).await },
                    )) as Delegation
                },
            )
            .with_team_mode(team_mode),
        )
    }

    pub(super) fn can_launch_teammates(&self, scope: &DelegationScope) -> bool {
        (self.interactive && self.live_background || self.background.team_session_id().is_some())
            && self.settings.agent_teams_enabled()
            && scope.ancestors.is_empty()
    }

    pub(in crate::agent_profiles) fn refresh_profiles(&self) -> Arc<Definitions> {
        self.catalog
            .refresh(&self.context_files.explicit_workspace_directories())
    }

    pub(in crate::agent_profiles) fn permits_agent(&self, name: &str) -> bool {
        self.selection.permits_agent(name) && self.settings.permissions.permits_agent(name)
    }

    pub(in crate::agent_profiles) fn fork_policy(&self) -> u64 {
        self.settings
            .permissions
            .subagent_policy(self.permissions, &self.protected)
    }
}
