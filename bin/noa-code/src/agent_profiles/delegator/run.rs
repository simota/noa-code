use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use noa_code_agent::{Agent, DelegatedTask, Interrupt, Observer, TeamMessageRole};
use noa_code_core::{StopReason, TokenUsage, ToolOutput};
use noa_code_tools::AgentDefinition;

use crate::print_output::SubagentTranscript;
use crate::providers::ClientCompaction;
use crate::worktree::RecordedCheckout;
use crate::{background_tasks, mcp, runtime};

use super::super::child_run::run_child;
use super::super::child_skill::ChildSkillModel;
use super::super::followups::{ChildConversation, Followups};
use super::super::observer::QuietAgent;
use super::super::profile_context::apply_memory_prompt;
use super::super::report::{finish_worktree, reviewed_report};
use super::super::revival::{
    MemoryRevival, Revival, RevivalHistory, revival_prompt, run_reopened, run_saved,
};
use super::super::skill_runner::{ExportedAgent, WorkflowLink};
use super::super::stall;
use super::super::store::{McpProfile, SavedAgent, Store};
use super::{ActiveWorktree, DelegationScope, Delegator, ParentModel};

mod checkout;
mod choice;

use checkout::assign_followup;
use choice::subagent_selection;

struct Prepared {
    task: DelegatedTask,
    agent: Agent,
    observer: QuietAgent,
    record: Option<Revival>,
    resumed: bool,
    followup: Option<(Followups, String)>,
    job_id: Option<String>,
    exported: Option<ExportedAgent>,
    workflow: Option<WorkflowLink>,
    connections: Option<mcp::ProfileConnections>,
    temporary: Option<ActiveWorktree>,
    recorded: Option<RecordedCheckout>,
    mcp_binding: Option<McpProfile>,
    teammate: bool,
    skill_model: ChildSkillModel,
    children: Option<Followups>,
    plan: bool,
    model: String,
    effort: String,
    explicit_effort: Option<String>,
    auto_compact_window: Option<u32>,
    compaction: ClientCompaction,
    parent_tool_use_id: Option<String>,
}

impl Prepared {
    fn new_saved_store(&self) -> Option<Store> {
        let (inbox, _) = self.followup.as_ref().filter(|_| !self.resumed)?;
        inbox.store()
    }
}

#[derive(Default)]
pub(in crate::agent_profiles) struct AgentRun {
    pub(in crate::agent_profiles) job: Option<background_tasks::Job>,
    pub(in crate::agent_profiles) disallowed_tools: Vec<String>,
    pub(in crate::agent_profiles) skill_permissions: Option<noa_code_tools::SkillPermissions>,
    pub(in crate::agent_profiles) usage_skill: Option<String>,
    pub(in crate::agent_profiles) exported: Option<ExportedAgent>,
    pub(in crate::agent_profiles) inherited_effort: Option<String>,
    pub(in crate::agent_profiles) revival: Option<Revival>,
    pub(in crate::agent_profiles) parent_tool_use_id: Option<String>,
    pub(in crate::agent_profiles) subagent_transcript: Option<Box<SubagentTranscript>>,
    pub(in crate::agent_profiles) workflow: Option<WorkflowLink>,
}

impl Delegator {
    pub(in crate::agent_profiles) async fn run(
        self: &Arc<Self>,
        task: DelegatedTask,
        definition: AgentDefinition,
        cwd: PathBuf,
        scope: DelegationScope,
        mut launch: AgentRun,
    ) -> ToolOutput {
        noa_code_tools::with_skill_permissions(
            launch.skill_permissions.take(),
            Box::pin(self.run_in_skill_scope(task, definition, cwd, scope, launch)),
        )
        .await
    }

    async fn run_in_skill_scope(
        self: &Arc<Self>,
        task: DelegatedTask,
        definition: AgentDefinition,
        cwd: PathBuf,
        scope: DelegationScope,
        launch: AgentRun,
    ) -> ToolOutput {
        let AgentRun {
            job,
            disallowed_tools,
            revival,
            skill_permissions: _,
            usage_skill,
            exported,
            inherited_effort,
            parent_tool_use_id,
            subagent_transcript,
            workflow,
        } = launch;
        let rules = &self.settings.permissions;
        if scope.interrupt.as_ref().is_some_and(Interrupt::requested) {
            return ToolOutput::error("The background subagent was stopped before it started.");
        }
        let job_id = job.as_ref().map(|job| job.id.clone());
        let teammate = job.as_ref().is_some_and(background_tasks::Job::is_teammate);
        let split_pane = job
            .as_ref()
            .is_some_and(background_tasks::Job::has_teammate_pane);
        let own_worktree = match definition.isolation.as_deref() {
            Some("worktree") => true,
            None => task.worktree,
            Some(_) => return ToolOutput::error("Unsupported subagent isolation mode."),
        };
        let agent_plan = match self.subagent_plan(&definition, teammate) {
            Ok(plan) => plan || scope.plan,
            Err(error) => return error,
        };
        let memory = self.memory_for(&cwd, &task.agent, &definition);
        let selection = match subagent_selection(
            &task,
            &definition,
            disallowed_tools,
            memory.is_some(),
            workflow.as_ref(),
        ) {
            Ok(selection) => selection,
            Err(error) => return ToolOutput::error(error),
        };
        let inherited = self.permitted_tools(&scope, &selection, teammate, agent_plan);
        let ParentModel {
            model,
            effort,
            explicit_effort,
        } = match self.subagent_model(
            &task,
            &definition,
            &scope,
            revival.as_ref(),
            inherited_effort.as_deref(),
        ) {
            Ok(choice) => choice,
            Err(error) => return error,
        };
        let mut reopened = match self.reopen_teammate(
            revival.as_ref(),
            job_id.as_deref(),
            &cwd,
            (&model, &effort),
            &task,
        ) {
            Ok(reopened) => reopened,
            Err(error) => return error,
        };
        let mut recorded = match revival.as_ref().map(|record| &record.history) {
            Some(RevivalHistory::Memory(memory)) => memory.worktree.clone(),
            _ => None,
        };
        let team_lead = (teammate && scope.can_send).then(|| scope.clone());
        let (cwd, inherited, worktree, mut temporary) = match self
            .subagent_checkout(
                revival.as_ref(),
                (&mut reopened, &mut recorded),
                own_worktree,
                cwd,
                inherited,
                scope.worktree,
            )
            .await
        {
            Ok(checkout) => checkout,
            Err(error) => return error,
        };
        let (inherited, mut tools) = self.teammate_scoped(inherited, teammate);
        let followup = match assign_followup(
            scope.followups,
            exported.as_ref().map(|agent| agent.id().to_owned()),
            job_id.clone(),
            revival.is_some(),
            worktree.as_ref(),
            &mut temporary,
            &mut recorded,
        )
        .await
        {
            Ok(followup) => followup,
            Err(error) => return error,
        };
        let can_delegate = scope.remaining > 1 && selection.permits("Agent");
        let children = followup
            .as_ref()
            .filter(|_| can_delegate && exported.is_none())
            .map(|(inbox, id)| inbox.child(id));
        let can_send = scope.can_send && (teammate || selection.permits("SendMessage"));
        if let Some(job) = job.as_ref().filter(|job| job.is_teammate())
            && self.selection.permits("ExitPlanMode")
            && selection.permits("ExitPlanMode")
        {
            tools.push(self.plan_tool(job, can_send));
        }
        if can_delegate || teammate && can_send {
            let mut ancestors = scope.ancestors;
            if let Some(id) = followup.as_ref().map(|(_, id)| id).or(job_id.as_ref()) {
                ancestors.push(id.clone());
            }
            let child_scope = DelegationScope {
                tools: inherited.into(),
                model: Some(ParentModel {
                    model: model.clone(),
                    effort: effort.clone(),
                    explicit_effort: explicit_effort.clone(),
                }),
                remaining: scope.remaining.saturating_sub(1),
                worktree: worktree.clone(),
                followups: children.clone(),
                can_send,
                interrupt: scope.interrupt.clone(),
                ancestors,
                plan: agent_plan,
            };
            if can_send && (teammate || child_scope.followups.is_some()) {
                tools.push(self.message_tool(
                    child_scope.clone(),
                    teammate.then_some(TeamMessageRole::Teammate),
                    team_lead,
                ));
            }
            if can_delegate {
                self.push_agent_tool(&mut tools, child_scope, teammate);
            }
        }
        let (connections, mcp_binding) =
            if split_pane || !teammate && !agent_plan && !rules.planning() {
                let interrupt = scope.interrupt.clone().or_else(runtime::active_interrupt);
                match self
                    .profile_connections(&definition, &cwd, None, interrupt.as_ref())
                    .await
                {
                    Ok(connections) => {
                        let binding = connections.as_ref().and_then(|connections| {
                            self.scope_mcp_tools(
                                connections,
                                &definition,
                                worktree.is_some(),
                                &selection,
                                teammate,
                                &mut tools,
                            )
                        });
                        (connections, binding)
                    }
                    Err(error) => {
                        let (note, _) = finish_worktree(temporary, false).await;
                        return ToolOutput::error(format!("{error}{note}"));
                    }
                }
            } else {
                (None, None)
            };
        let (mut system, auto_compact_window, loaded_usage_skills) = self.subagent_system(
            &definition,
            teammate,
            split_pane,
            worktree.is_some(),
            job.as_ref(),
            usage_skill,
        );
        if let Some(schema) = workflow.as_ref().and_then(|link| link.schema.as_ref()) {
            match noa_code_tools::StructuredOutput::new(&schema.to_string()) {
                Ok(tool) => tools.push(Box::new(tool)),
                Err(error) => {
                    drop(connections);
                    let (note, _) = finish_worktree(temporary, false).await;
                    return ToolOutput::error(format!("{error}{note}"));
                }
            }
            crate::append_prompt(
                &mut system,
                "Submit your final answer using the StructuredOutput tool matching the requested JSON Schema.",
            );
        }
        let compaction = self.compaction_mode(&model, auto_compact_window);
        let (client, conversation_worker, skill_model) = self.client(
            &task.agent,
            model.clone(),
            effort.clone(),
            compaction,
            split_pane,
        );
        let agent = self.subagent(
            client,
            tools,
            system,
            worktree.as_ref(),
            cwd,
            definition.max_turns.unwrap_or(self.max_turns),
        );
        let resumed = revival.is_some();
        let record = revival.or_else(|| {
            let job = job
                .as_ref()
                .filter(|job| job.is_teammate() && !split_pane)?;
            followup.as_ref()?;
            Some(Revival {
                name: job.teammate_name().into(),
                kind: task.agent.clone(),
                description: task.description.clone(),
                profile: task.agent_was_explicit.then(|| task.agent.clone()),
                source: definition.source,
                workspace_root: definition.workspace_hook_root.clone(),
                cwd: agent.cx.cwd.clone(),
                worktree: worktree.clone(),
                model: ParentModel {
                    model: model.clone(),
                    effort: effort.clone(),
                    explicit_effort: explicit_effort.clone(),
                },
                parent_tool_use_id: parent_tool_use_id.clone(),
                history: RevivalHistory::Memory(MemoryRevival::default()),
            })
        });
        let mut observer = QuietAgent::new(
            scope.interrupt,
            job,
            agent_plan,
            self.background.clone(),
            self.shutdown.clone(),
        )
        .with_profile_hooks(if resumed {
            definition.hooks.clone()
        } else {
            self.catalog.profile_hooks(&definition)
        })
        .with_usage_context(self, connections.as_ref());
        observer.loaded_usage_skills = loaded_usage_skills;
        observer.subagent_transcript = subagent_transcript;
        observer.memory = apply_memory_prompt(&agent, rules, memory);
        observer.conversation_worker = conversation_worker;
        observer.skill_model = Some(skill_model.clone());
        observer.skill_shell = self.skill_shell(worktree.as_ref());
        if let Some(stall) = workflow.as_ref().and_then(|link| link.stall) {
            observer.stall = stall::StallWatch::new(stall);
        }
        observer.workflow = workflow.clone();
        if let Some(reopened) = reopened {
            return Box::pin(run_reopened(
                &agent,
                &task.agent,
                reopened,
                (temporary, observer, connections),
            ))
            .await;
        }
        let prepared = Prepared {
            task,
            agent,
            observer,
            record,
            resumed,
            followup,
            job_id,
            exported,
            workflow,
            connections,
            temporary,
            recorded,
            mcp_binding,
            teammate,
            skill_model,
            children,
            plan: agent_plan,
            model,
            effort,
            explicit_effort,
            auto_compact_window,
            compaction,
            parent_tool_use_id,
        };
        match prepared.new_saved_store() {
            Some(store) => Box::pin(self.run_new_saved(prepared, store)).await,
            None => Box::pin(self.run_prepared(prepared)).await,
        }
    }

    async fn run_new_saved(&self, prepared: Prepared, store: Store) -> ToolOutput {
        let Prepared {
            task,
            agent,
            observer,
            record,
            followup,
            connections,
            temporary,
            recorded,
            mcp_binding,
            teammate,
            plan: agent_plan,
            model,
            effort,
            explicit_effort,
            auto_compact_window,
            compaction,
            parent_tool_use_id,
            ..
        } = prepared;
        let rules = &self.settings.permissions;
        let (inbox, id) = followup.as_ref().expect("saved subagent inbox");
        let mut saved = SavedAgent {
            id: id.clone(),
            name: task.name,
            teammate,
            ancestors: inbox.ancestors.clone(),
            max_turns: agent.max_turns,
            auto_compact_window,
            explicit_effort,
            policy: rules.subagent_policy(self.permissions, &self.protected),
            worktree: recorded,
            mcp: mcp_binding,
            revival: record.as_ref().map(Revival::saved_metadata),
            fork_description: None,
            parent_tool_use_id,
            description: Some(task.description.clone()),
            user_stopped: false,
        };
        let config = self.saved_config(&agent, model, effort, agent_plan, compaction, &task.agent);
        let mut journal = match store.create(&saved, config) {
            Ok(journal) => journal,
            Err(error) => {
                drop(connections);
                let (note, _) = finish_worktree(temporary, false).await;
                return ToolOutput::error(format!("Cannot save subagent: {error}{note}"));
            }
        };
        if let Some(mut record) = record {
            record.history = RevivalHistory::Saved(store.clone());
            inbox.record_revival(id.clone(), record);
        }
        run_saved(
            &agent,
            &mut saved,
            &task.agent,
            Some(&task.prompt),
            (Vec::new(), None),
            (&store, &mut journal),
            (temporary, observer, connections),
        )
        .await
    }

    async fn run_prepared(&self, prepared: Prepared) -> ToolOutput {
        let Prepared {
            task,
            mut agent,
            mut observer,
            mut record,
            resumed,
            followup,
            job_id,
            exported,
            workflow,
            connections,
            temporary,
            mut recorded,
            mcp_binding,
            teammate,
            skill_model,
            children,
            plan: agent_plan,
            model,
            parent_tool_use_id,
            ..
        } = prepared;
        let history = match record.as_ref().map(|record| &record.history) {
            Some(RevivalHistory::Memory(memory)) if resumed => {
                observer.read_state = memory.reads.clone();
                memory.history.clone()
            }
            _ => (Vec::new(), None),
        };
        let prompt = if resumed {
            revival_prompt(&observer, &history.0)
        } else {
            task.prompt
        };
        let read_state = observer.read_state.clone();
        let interrupt = observer.interrupt();
        let finishing_job = observer.job.clone();
        let started = Instant::now();
        let exported_usage = matches!(&exported, Some(ExportedAgent::Tool(_)))
            .then(|| Arc::new(Mutex::new(TokenUsage::default())));
        observer.exported_usage = exported_usage.clone();
        let outcome = run_child(
            &agent,
            &prompt,
            (
                followup
                    .as_ref()
                    .map(|(_, id)| id)
                    .or(job_id.as_ref())
                    .map(String::as_str)
                    .or_else(|| exported.as_ref().map(ExportedAgent::id)),
                &task.agent,
            ),
            history,
            observer,
            None,
        )
        .await;
        let elapsed = started.elapsed();
        if let Some(link) = &workflow {
            link.record_outcome(&outcome);
        }
        drop(connections);
        let completed = outcome
            .as_ref()
            .is_ok_and(|outcome| outcome.stop == StopReason::EndTurn)
            && job_id
                .as_ref()
                .is_none_or(|id| !self.background.has_child_shells(id));
        let (worktree_note, removed) = finish_worktree(temporary, completed).await;
        if removed && let Some(recorded) = &mut recorded {
            recorded.mark_removed();
        }
        let user_stopped = finishing_job
            .as_ref()
            .is_some_and(background_tasks::Job::finish_subagent);
        if let Some((inbox, id)) = &followup
            && let Some(mut record) = record.take()
            && let RevivalHistory::Memory(memory) = &mut record.history
        {
            if let Ok(outcome) = &outcome {
                memory.history = (outcome.messages.clone(), Some(outcome.stop.clone()));
                memory.reads = read_state.clone();
            }
            memory.worktree = recorded.clone();
            inbox.record_revival(id.clone(), record);
        }
        let exported_report = exported.map(|exported| {
            let usage = exported_usage.map(|usage| {
                let usage = usage.lock().expect("exported Agent usage").clone();
                (model, elapsed, usage)
            });
            exported.report(&task.agent, &worktree_note, outcome.as_ref(), usage)
        });
        match outcome {
            Ok(outcome) => {
                if !teammate
                    && exported_report
                        .as_ref()
                        .is_none_or(|report| !report.is_error)
                    && let Some((followups, id)) = followup
                {
                    if let Some(binding) = &mcp_binding {
                        agent
                            .tools
                            .retain(|tool| !binding.tools.contains(&tool.spec().name));
                    }
                    let mut conversation = ChildConversation {
                        kind: task.agent,
                        name: task.name,
                        description: task.description,
                        parent_tool_use_id,
                        agent,
                        skill_model: Some(skill_model),
                        children,
                        worktree: recorded,
                        mcp: mcp_binding,
                        plan: agent_plan,
                        messages: Vec::new(),
                        stop: None,
                        read_state,
                        user_stopped,
                    };
                    let report = if let Some(report) = exported_report {
                        conversation.messages = outcome.messages;
                        conversation.stop = Some(outcome.stop);
                        report
                    } else {
                        conversation
                            .record(&id, &worktree_note, outcome, interrupt.as_ref())
                            .await
                    };
                    followups.insert(id, conversation);
                    report
                } else if let Some(report) = exported_report {
                    report
                } else {
                    reviewed_report(
                        &agent.cx.cwd,
                        &task.agent,
                        &worktree_note,
                        &outcome,
                        interrupt.as_ref(),
                    )
                    .await
                }
            }
            Err(error) => exported_report.unwrap_or_else(|| {
                ToolOutput::error(format!(
                    "Subagent {} failed: {error}{worktree_note}",
                    task.agent
                ))
            }),
        }
    }
}
