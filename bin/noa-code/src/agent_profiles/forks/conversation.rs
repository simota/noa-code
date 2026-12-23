use std::sync::Arc;

use noa_code_agent::{Agent, SessionConfig, SessionJournal, SharedTool, UsageRecorder};
use noa_code_core::{StopReason, Tool, ToolOutput};
use noa_code_tools::memory::MemoryDirectory;
use noa_code_tools::{ReadState, SkillShellRuntime, WorktreePaths};

use crate::{background_tasks, runtime, sdk_hooks, shutdown};

use super::super::child_run::run_child;
use super::super::child_skill::ChildSkillModel;
use super::super::delegator::{DelegationScope, Delegator, ParentModel};
use super::super::observer::QuietAgent;
use super::super::report::{reviewed_report, target_label};
use super::super::{FORK_FILES, SESSION_USAGE};

pub(crate) struct ConversationFork {
    pub(crate) agent: Agent,
    pub(crate) config: SessionConfig,
    pub(crate) history: runtime::History,
    pub(crate) compaction: Option<noa_code_agent::ContextCompaction>,
    pub(crate) read_state: ReadState,
    pub(crate) memory: Option<MemoryDirectory>,
    pub(crate) hooks: Option<sdk_hooks::ToolHooks>,
    pub(crate) parent_tool_use_id: Option<String>,
    pub(crate) skill_shell: SkillShellRuntime,
    pub(crate) skill_model: Option<ChildSkillModel>,
    pub(crate) usage: UsageRecorder,
    pub(crate) planning: bool,
    pub(crate) policy: Option<u64>,
}

pub(in crate::agent_profiles) struct ForkResumeContext {
    pub(in crate::agent_profiles) parent: Arc<noa_code_agent::ForkParent>,
    pub(in crate::agent_profiles) memory: Option<MemoryDirectory>,
    pub(in crate::agent_profiles) hooks: Option<sdk_hooks::ToolHooks>,
    pub(in crate::agent_profiles) usage: UsageRecorder,
    pub(in crate::agent_profiles) from_user: bool,
}

impl ForkResumeContext {
    pub(in crate::agent_profiles) fn from_request() -> Result<Self, ToolOutput> {
        let Some(files) = FORK_FILES.try_with(Clone::clone).ok().flatten() else {
            return Err(ToolOutput::error(
                "The parent session is unavailable for resuming this fork.",
            ));
        };
        let Some(parent) = files.parent.lock().expect("fork parent").clone() else {
            return Err(ToolOutput::error(
                "The parent request is unavailable for resuming this fork.",
            ));
        };
        let Some(usage) = SESSION_USAGE.try_with(Clone::clone).ok().flatten() else {
            return Err(ToolOutput::error(
                "The parent session is unavailable for resuming this fork.",
            ));
        };
        Ok(Self {
            parent,
            memory: files.memory,
            hooks: sdk_hooks::active_tool_hooks(),
            usage,
            from_user: false,
        })
    }
}

impl From<ConversationFork> for ForkResumeContext {
    fn from(fork: ConversationFork) -> Self {
        let active = fork.agent.client.selected_for_request();
        let model = active
            .map(|(model, _)| model.to_owned())
            .unwrap_or(fork.config.model);
        let client = active
            .and_then(|(_, client)| client.shared_client())
            .unwrap_or_else(|| Arc::from(fork.agent.client));
        Self {
            parent: Arc::new(noa_code_agent::ForkParent {
                client,
                model: Some(model),
                tools: fork.agent.tools.into_iter().map(Arc::from).collect(),
                system: fork.agent.system,
                messages: Vec::new(),
                compaction: None,
            }),
            memory: fork.memory,
            hooks: fork.hooks,
            usage: fork.usage,
            from_user: true,
        }
    }
}

impl ConversationFork {
    pub(super) fn bind_worktree(
        &mut self,
        delegator: &Arc<Delegator>,
        paths: &WorktreePaths,
        job: &background_tasks::Job,
        tools: &Arc<[SharedTool]>,
    ) {
        self.agent.tools = tools
            .iter()
            .cloned()
            .map(|tool| Box::new(tool) as Box<dyn Tool>)
            .collect();
        let scope = DelegationScope {
            tools: tools.clone(),
            model: Some(ParentModel {
                model: self.config.model.clone(),
                effort: self.config.effort.clone(),
                explicit_effort: None,
            }),
            remaining: 1,
            worktree: Some(paths.clone()),
            followups: None,
            can_send: false,
            interrupt: Some(job.interrupt.clone()),
            ancestors: vec![job.id.clone()],
            plan: self.planning,
        };
        delegator.bind_context_tool(&mut self.agent.tools, &scope, None);
        self.agent.cx.cwd = paths.root.clone();
        self.skill_shell = delegator.skill_shell(Some(paths));
        self.agent.file_instructions = delegator.instructions_for(Some(paths));
        self.config.cwd = paths.root.clone();
        if let Some(profile) = &mut self.config.agent {
            profile.tools = Some(
                self.agent
                    .tools
                    .iter()
                    .map(|tool| tool.spec().name)
                    .collect(),
            );
        }
    }

    pub(super) async fn run_child(
        &mut self,
        prompt: &str,
        job: background_tasks::Job,
        tasks: background_tasks::Tasks,
        shutdown: Option<shutdown::Recording>,
        journal: &mut SessionJournal,
        name: Option<&str>,
    ) -> (ToolOutput, bool) {
        let interrupt = job.interrupt.clone();
        let target = target_label(&job.id, name);
        let observer = QuietAgent::new(
            Some(interrupt.clone()),
            Some(job),
            self.planning,
            tasks,
            shutdown,
        )
        .with_read_state(self.read_state.clone())
        .with_memory(self.memory.clone())
        .with_skill_shell(self.skill_shell.clone())
        .with_skill_model(self.skill_model.clone());
        let mut observer = observer;
        if let Some(hooks) = &self.hooks
            && let Some(parent) = &self.parent_tool_use_id
        {
            observer.subagent_transcript = hooks
                .subagent_output()
                .and_then(|output| output.start(Some(parent.clone()), None, false));
        }
        SESSION_USAGE
            .scope(
                Some(self.usage.clone()),
                sdk_hooks::with_tool_hooks(self.hooks.clone(), async {
                    let result = run_child(
                        &self.agent,
                        prompt,
                        (None, "fork"),
                        self.history.clone(),
                        observer,
                        Some(journal),
                    )
                    .await;
                    match result {
                        Ok(outcome) => {
                            let stop_saved = match outcome.stop {
                                StopReason::Interrupted => journal.interrupt(),
                                StopReason::ContextExceeded => journal.context_exceeded(),
                                _ => Ok(()),
                            };
                            let output = reviewed_report(
                                &self.agent.cx.cwd,
                                "fork",
                                &target,
                                &outcome,
                                Some(&interrupt),
                            )
                            .await;
                            self.history = (outcome.messages, Some(outcome.stop));
                            self.compaction = journal.compaction().cloned();
                            let output = match stop_saved {
                                Ok(()) => output,
                                Err(error) => ToolOutput::error(format!(
                                    "Cannot save fork{target}\n\n{error}"
                                )),
                            };
                            (output, true)
                        }
                        Err(error) => (
                            ToolOutput::error(format!(
                                "Conversation fork failed{target}\n\n{error}"
                            )),
                            false,
                        ),
                    }
                }),
            )
            .await
    }
}
