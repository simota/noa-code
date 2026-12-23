use std::path::PathBuf;
use std::sync::Arc;

use noa_code_agent::{
    DelegatedTask, Delegation, Interrupt, SessionAgent, SessionConfig, SharedTool,
};
use noa_code_core::ToolOutput;
use noa_code_tools::{
    AgentDefinition, ClaudePermissionMode, PermissionMode, ReadState, valid_agent_name,
};
use serde_json::Value;

use crate::managed_sessions::{parse_session_id, random_session_id};
use crate::providers::Backend;
use crate::{background_tasks, runtime, sdk_hooks};

use super::super::child_skill::ChildSkillModel;
use super::super::followups::Followups;
use super::super::forks::{
    ConversationFork, ConversationForks, ForkRun, ForkWorktree, conversation_fork_tool,
};
use super::super::skill_runner::{ExportedAgent, SkillOptions};
use super::super::{FORK_FILES, SESSION_USAGE, SKILL_EFFORT};
use super::run::AgentRun;
use super::{DelegationScope, Delegator};

impl Delegator {
    pub(in crate::agent_profiles) async fn launch(
        self: &Arc<Self>,
        mut task: DelegatedTask,
        cwd: PathBuf,
        scope: DelegationScope,
        skill: Option<SkillOptions>,
        exported: Option<ExportedAgent>,
    ) -> ToolOutput {
        if self.background.spend().exhausted() {
            return ToolOutput::error(noa_code_agent::BUDGET_LIMIT_REACHED);
        }
        if scope.interrupt.as_ref().is_some_and(Interrupt::requested) {
            return ToolOutput::error("The spawning subagent was interrupted.");
        }
        if skill.is_some() {
            if let Err(error) = self
                .settings
                .permissions
                .authorize_agent(&task.agent, self.approve)
            {
                return error;
            }
        } else {
            task = match self.authorize_launch(task).await {
                Ok(task) => task,
                Err(error) => return error,
            };
            if self.background.spend().exhausted() {
                return ToolOutput::error(noa_code_agent::BUDGET_LIMIT_REACHED);
            }
        }
        if task.name.as_deref().is_some_and(|name| {
            !valid_agent_name(name) || name == "main" || parse_session_id(name).is_ok()
        }) {
            return ToolOutput::error(
                "Invalid subagent name. Choose a name without spaces or colons, distinct from main and agent IDs.",
            );
        }
        if task.agent == "fork" && skill.is_none() {
            return self.launch_model_fork(task, cwd, scope);
        }
        let profiles = self.refresh_profiles();
        let Some(definition) = profiles
            .get(&task.agent)
            .filter(|_| self.selection.permits_agent(&task.agent))
            .cloned()
        else {
            return ToolOutput::error(format!(
                "Unknown subagent {:?}. Select an agent type from the tool description.",
                task.agent
            ));
        };
        let teammate = self.can_launch_teammates(&scope)
            && skill.is_none()
            && task.name.is_some()
            && !task.worktree;
        let inherited_effort = if !teammate && skill.is_none() {
            SKILL_EFFORT
                .try_with(|source| source.as_ref().and_then(|source| source()))
                .ok()
                .flatten()
        } else {
            None
        };
        let background = exported.is_none()
            && (teammate || task.background || skill.is_none() && definition.background);
        if background && self.background.has_teammate_ancestor(&scope.ancestors) {
            return ToolOutput::error("Teammates can launch foreground subagents only.");
        }
        let parent_tool_use_id = noa_code_agent::active_tool_use_id();
        let subagent_transcript = sdk_hooks::active_tool_hooks()
            .and_then(|hooks| hooks.subagent_output())
            .and_then(|output| {
                output.start(
                    parent_tool_use_id.clone(),
                    skill.as_ref().map(|skill| skill.name.as_str()),
                    !background || skill.is_some(),
                )
            });
        let parent_tool_use_id = parent_tool_use_id.or_else(|| {
            subagent_transcript
                .as_ref()
                .map(|transcript| transcript.parent_tool_use_id().to_owned())
        });
        let (skill, disallowed_tools, skill_permissions, usage_skill) = skill
            .map(|skill| {
                (
                    Some(skill.origin),
                    skill.disallowed_tools,
                    Some(skill.permissions),
                    Some(skill.name),
                )
            })
            .unwrap_or_default();
        let own_worktree = task.worktree || definition.isolation.as_deref() == Some("worktree");
        let limit = skill
            .is_none()
            .then(|| self.settings.concurrent_subagents());
        let promotable = !background
            && (self.background_worker || self.interactive && self.live_background)
            && scope.model.is_none()
            && skill.is_none()
            && (scope.worktree.is_none() || own_worktree);
        if !self.settings.background_tasks_enabled() || !(background || promotable) {
            let _slot = match self.background.enter_inline_subagent(limit) {
                Ok(slot) => slot,
                Err(error) => return error,
            };
            return self
                .run(
                    task,
                    definition,
                    cwd,
                    scope,
                    AgentRun {
                        disallowed_tools,
                        skill_permissions,
                        usage_skill,
                        exported,
                        inherited_effort,
                        parent_tool_use_id,
                        subagent_transcript,
                        ..AgentRun::default()
                    },
                )
                .await;
        }
        if scope.worktree.is_some() && !own_worktree {
            return ToolOutput::error(
                "A background subagent needs its own worktree when its launcher uses an isolated worktree.",
            );
        }
        let store = scope.followups.as_ref().and_then(Followups::store);
        let id = match random_session_id() {
            Ok(id) => id,
            Err(error) => {
                return ToolOutput::error(format!("Cannot allocate a background task ID: {error}"));
            }
        };
        let spawn = background_tasks::Spawn {
            transcript: store.map(|store| store.transcript(&id)),
            id,
            description: task.description.clone(),
            name: task.name.clone(),
            agent_type: task.agent.clone(),
            ancestors: background_tasks::launch_ancestors(&scope.ancestors),
            depth: self
                .settings
                .subagent_depth()
                .saturating_sub(scope.remaining)
                + 1,
            limit,
            skill,
        };
        let profile = task.agent_was_explicit.then(|| task.agent.clone());
        let parent = promotable
            .then(|| scope.interrupt.clone().or_else(runtime::active_interrupt))
            .flatten();
        let start = self.background_run(
            task,
            definition,
            cwd,
            scope,
            AgentRun {
                disallowed_tools,
                skill_permissions,
                usage_skill,
                inherited_effort,
                parent_tool_use_id,
                subagent_transcript,
                ..AgentRun::default()
            },
        );
        if promotable {
            let observer = noa_code_tools::hooks::bash_observer();
            self.background
                .run_foreground_agent(spawn, parent, move |job| {
                    Box::pin(noa_code_tools::hooks::with_bash_observer(
                        observer,
                        start(job),
                    ))
                })
                .await
        } else if teammate && self.settings.permissions.planning() {
            self.background
                .launch_planning_teammate(spawn, profile, start)
        } else if teammate {
            self.background.launch_teammate(spawn, profile, start)
        } else {
            self.background.launch(spawn, start)
        }
    }

    fn launch_model_fork(
        self: &Arc<Self>,
        task: DelegatedTask,
        cwd: PathBuf,
        scope: DelegationScope,
    ) -> ToolOutput {
        if scope.model.is_some()
            || !self.settings.model_forks_enabled()
            || !self.permits_agent("fork")
        {
            return ToolOutput::rejected(
                "Conversation forks are unavailable under the active settings.",
            );
        }
        let rules = &self.settings.permissions;
        if task.worktree && rules.sandbox_mode(self.permissions) == PermissionMode::ReadOnly {
            return ToolOutput::rejected("Cannot create a subagent worktree in read-only mode.");
        }
        let Some(files) = FORK_FILES.try_with(Clone::clone).ok().flatten() else {
            return ToolOutput::error("The parent session is unavailable for forking.");
        };
        let Some(parent) = files.parent.lock().expect("fork parent").clone() else {
            return ToolOutput::error("The parent request is unavailable for forking.");
        };
        let Some(usage) = SESSION_USAGE.try_with(Clone::clone).ok().flatten() else {
            return ToolOutput::error("The parent session is unavailable for forking.");
        };
        let read_state = ReadState::default();
        if let Err(error) = files
            .read_state
            .snapshot()
            .and_then(|snapshot| read_state.restore_snapshot(&Value::Array(snapshot)))
        {
            return ToolOutput::error(format!("Cannot copy the parent file history: {error}"));
        }
        let (selected_model, effort) = self.model.read().expect("session model selection").clone();
        let model = parent.model.clone().unwrap_or(selected_model);
        let effort = parent.client.request_effort().unwrap_or(effort);
        let mut skill_model =
            ChildSkillModel::new(self.backend, &self.settings, model.clone(), effort.clone());
        let client = skill_model.inherit_client(&parent.client);
        let planning = rules.planning();
        let tools: Vec<_> = parent
            .tools
            .iter()
            .cloned()
            .map(SharedTool::from)
            .map(conversation_fork_tool)
            .collect();
        let config = SessionConfig {
            cwd: cwd.clone(),
            provider: self.backend.name().into(),
            model: model.clone(),
            effort,
            permissions: rules
                .active_mode()
                .map_or(self.permissions.name(), ClaudePermissionMode::name)
                .into(),
            compaction: self.compaction.enabled(&self.settings),
            system: self.primary_instructions.clone(),
            agent: Some(SessionAgent {
                name: "fork".into(),
                tools: Some(tools.iter().map(|tool| tool.spec().name).collect()),
                disallowed_tools: Vec::new(),
            }),
        };
        let fork = ConversationFork {
            agent: self.fork_agent(
                (model, client),
                tools,
                parent.system.clone(),
                cwd,
                self.max_turns,
            ),
            config,
            history: (parent.messages.clone(), None),
            compaction: parent.compaction.clone(),
            read_state,
            memory: files.memory,
            hooks: sdk_hooks::active_tool_hooks(),
            parent_tool_use_id: noa_code_agent::active_tool_use_id(),
            skill_shell: self.skill_shell(None),
            skill_model: Some(skill_model),
            usage,
            planning,
            policy: Some(self.fork_policy()),
        };
        ConversationForks {
            shutdown: self.shutdown.clone(),
            resumes: scope
                .followups
                .as_ref()
                .and_then(Followups::forks)
                .unwrap_or_default(),
            ..Default::default()
        }
        .start(
            ForkRun {
                conversation: fork,
                description: task.description,
                name: task.name,
                store: scope.followups.as_ref().and_then(Followups::store),
                checkout: None,
                user_stopped: false,
            },
            task.prompt,
            &self.background,
            task.worktree.then(|| ForkWorktree {
                delegator: self.clone(),
                parent: scope.worktree,
            }),
            Some(self.settings.concurrent_subagents()),
        )
        .unwrap_or_else(|error| {
            ToolOutput::error(format!("Cannot launch the conversation fork: {error}"))
        })
    }

    pub(super) fn background_run(
        self: &Arc<Self>,
        task: DelegatedTask,
        definition: AgentDefinition,
        cwd: PathBuf,
        mut scope: DelegationScope,
        mut launch: AgentRun,
    ) -> impl FnOnce(background_tasks::Job) -> Delegation + use<> {
        let delegator = self.clone();
        let usage = SESSION_USAGE.try_with(Clone::clone).ok().flatten();
        let hooks = sdk_hooks::active_tool_hooks();
        move |job: background_tasks::Job| {
            scope.interrupt = Some(job.interrupt.clone());
            launch.job = Some(job.clone());
            Box::pin(SESSION_USAGE.scope(
                usage,
                sdk_hooks::with_tool_hooks(hooks, async move {
                    let work = noa_code_tools::checkpoints::with_checkpoint(
                        None,
                        Box::pin(delegator.run(task, definition, cwd, scope, launch)),
                    );
                    if job.is_teammate() {
                        delegator
                            .settings
                            .permissions
                            .with_teammate_permissions(
                                job.has_teammate_pane(),
                                move |lead| Some(job.teammate_permission_mode(lead)),
                                work,
                            )
                            .await
                    } else {
                        work.await
                    }
                }),
            )) as Delegation
        }
    }

    async fn authorize_launch(&self, mut task: DelegatedTask) -> Result<DelegatedTask, ToolOutput> {
        let rules = &self.settings.permissions;
        let Some(replacement) = rules
            .authorize_agent_launch(&task.agent, self.approve, &task.permission_input())
            .await?
        else {
            return Ok(task);
        };
        let parse = |input: &Value| {
            DelegatedTask::parse(
                input,
                self.permits_agent("general-purpose"),
                self.backend != Backend::Anthropic || !self.settings.forces_subagent_model(),
            )
        };
        task = parse(&replacement.input)?;
        if let Some(input) = rules
            .review_agent_launch_rewrite(&task.agent, &replacement)
            .await?
        {
            task = parse(&input)?;
        }
        if !rules.permits_agent(&task.agent) {
            return Err(ToolOutput::rejected("denied by Claude Code settings"));
        }
        Ok(task)
    }
}
