use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use noa_code_agent::{DelegatedTask, Delegation, Outcome, SharedTool, UsageRecorder};
use noa_code_core::{Block, ModelError, Role, StopReason, TokenUsage, Tool, ToolOutput};
use noa_code_tools::{ForkedSkill, SkillOrigin, SkillShellRuntime};

use crate::{background_tasks, sdk_hooks, settings, shell_mode};

use super::SESSION_USAGE;
use super::delegator::{DelegationScope, Delegator};
use super::followups::{AgentContact, Followups};
use super::forks::ConversationFork;
use super::report::report;

mod workflow;

pub(super) use workflow::WorkflowLink;

#[derive(Clone)]
pub(crate) struct SkillRunner {
    pub(super) delegator: Arc<Delegator>,
    pub(super) scope: DelegationScope,
}

pub(super) struct SkillOptions {
    pub(super) name: String,
    pub(super) origin: SkillOrigin,
    pub(super) disallowed_tools: Vec<String>,
    pub(super) permissions: noa_code_tools::SkillPermissions,
}

pub(super) enum ExportedAgent {
    Skill(String),
    Tool(String),
}

impl ExportedAgent {
    pub(super) fn id(&self) -> &str {
        match self {
            Self::Skill(id) | Self::Tool(id) => id,
        }
    }

    pub(super) fn report(
        self,
        kind: &str,
        note: &str,
        outcome: Result<&Outcome, &ModelError>,
        usage: Option<(String, Duration, TokenUsage)>,
    ) -> ToolOutput {
        const LOGIN: &str = "Not logged in · Please run /login";
        let authentication_failed = match &outcome {
            Ok(outcome) => {
                matches!(&outcome.stop, StopReason::Failed(reason) if reason.starts_with("HTTP 401:"))
            }
            Err(error) => matches!(error, ModelError::Http { status: 401, .. }),
        };
        match self {
            Self::Skill(id) => {
                let text = if authentication_failed {
                    LOGIN.to_owned()
                } else {
                    match outcome {
                        Ok(outcome) if outcome.stop == StopReason::EndTurn => {
                            format!("{}{note}", outcome.final_text)
                        }
                        Ok(outcome) => report(kind, note, outcome).content,
                        Err(error) => format!("Subagent {kind} failed: {error}{note}"),
                    }
                };
                ToolOutput::ok(text).with_response(serde_json::json!({"agentId":id}))
            }
            Self::Tool(_) if authentication_failed => ToolOutput::error(format!(
                "Agent terminated early due to an API error: {LOGIN} (error type authentication_failed)"
            )),
            Self::Tool(id) => match outcome {
                Ok(outcome) if outcome.stop == StopReason::EndTurn => {
                    let (model, duration, usage) = usage.expect("exported Agent usage");
                    let input = usage.input_tokens.unwrap_or_default();
                    let output = usage.output_tokens.unwrap_or_default();
                    let read = usage.cache_read_input_tokens.unwrap_or_default();
                    let written = usage.cache_write_input_tokens.unwrap_or_default();
                    let uncached_input = input.saturating_sub(read).saturating_sub(written);
                    let count = outcome
                        .messages
                        .iter()
                        .flat_map(|message| &message.blocks)
                        .filter(|block| matches!(block, Block::ToolCall { .. }))
                        .count();
                    let mut content: Vec<_> = outcome
                        .messages
                        .iter()
                        .rev()
                        .find(|message| message.role == Role::Assistant)
                        .into_iter()
                        .flat_map(|message| &message.blocks)
                        .filter_map(|block| match block {
                            Block::Text(text) => {
                                Some(serde_json::json!({"type":"text","text":text}))
                            }
                            _ => None,
                        })
                        .collect();
                    if !note.is_empty() {
                        content.push(serde_json::json!({"type":"text","text":note.trim()}));
                    }
                    ToolOutput::ok("").with_response(serde_json::json!({
                        "status":"completed", "agentId":id, "content":content,
                        "resolvedModel":model, "totalToolUseCount":count,
                        "totalDurationMs":u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
                        "totalTokens":input.saturating_add(output),
                        "usage":{
                            "input_tokens":uncached_input, "output_tokens":output,
                            "cache_creation_input_tokens":written, "cache_read_input_tokens":read,
                        },
                    }))
                }
                Ok(outcome) => report(kind, note, outcome),
                Err(error) => ToolOutput::error(format!("Subagent {kind} failed: {error}{note}")),
            },
        }
    }
}

pub(super) struct CarriedRun {
    pub(super) job: background_tasks::Job,
    pub(super) arrival: background_tasks::agent_handoff::Arrival,
    pub(super) shells: Vec<shell_mode::process::Received>,
}

pub(super) enum RestoreRun<'a> {
    Message(&'a str),
    UserPrompt {
        message: &'a str,
        job: background_tasks::Job,
    },
    Carried(CarriedRun),
}

impl SkillRunner {
    pub(crate) fn standalone(delegator: Delegator, tools: Vec<Box<dyn Tool>>) -> Self {
        let scope = DelegationScope {
            tools: tools.into_iter().map(SharedTool::from).collect(),
            model: None,
            remaining: delegator.settings.subagent_depth(),
            worktree: None,
            followups: None,
            can_send: false,
            interrupt: None,
            ancestors: Vec::new(),
            plan: false,
        };
        Self {
            delegator: Arc::new(delegator),
            scope,
        }
    }

    pub(crate) fn skill_shell(&self) -> SkillShellRuntime {
        self.delegator.skill_shell(self.scope.worktree.as_ref())
    }

    pub(crate) fn fork_policy(&self) -> u64 {
        self.delegator.fork_policy()
    }

    pub(crate) fn follow_subagent(
        &self,
        followups: &Followups,
        id: &str,
        prompt: &str,
        parent: impl FnOnce() -> io::Result<ConversationFork>,
    ) -> ToolOutput {
        if !self.delegator.settings.background_tasks_enabled() {
            return ToolOutput::rejected(
                "Resuming a subagent from its transcript requires background tasks.",
            );
        }
        let forks = followups.forks();
        if let Some(forks) = &forks
            && !forks.matching(id, Some(id)).is_empty()
        {
            return forks.resume(id, prompt, &self.delegator, true);
        }
        let mut memory = Vec::new();
        followups.find(Some(id), id, &mut memory);
        if let Some((owner, _)) = memory.pop() {
            let contexts = match parent() {
                Ok(parent) => (parent.hooks, Some(parent.usage)),
                Err(error) => return ToolOutput::error(error.to_string()),
            };
            return self.follow_in_memory(owner, id, prompt, contexts);
        }
        let Some(store) = followups.store() else {
            return ToolOutput::error("This subagent has no conversation to resume.");
        };
        let (saved, parent) = match store
            .saved_subagent(id)
            .and_then(|saved| Ok((saved, parent()?)))
        {
            Ok(found) => found,
            Err(error) => {
                return ToolOutput::error(format!("Cannot reopen the saved subagent: {error}"));
            }
        };
        if saved.fork_description.is_some() {
            let Some(forks) = forks else {
                return ToolOutput::error("Saved conversation forks are unavailable here.");
            };
            return self
                .delegator
                .resume_saved_fork(saved, store, forks, prompt, parent.into());
        }
        let transcript = store.transcript(id);
        let kind = match noa_code_agent::Session::read(&transcript) {
            Ok(session) => match session.config.agent {
                Some(profile) => profile.name,
                None => return ToolOutput::error("Saved subagent has no tool configuration."),
            },
            Err(error) => return ToolOutput::error(format!("Cannot open saved subagent: {error}")),
        };
        let spawn = background_tasks::Spawn {
            id: saved.id.clone(),
            description: saved.description.clone().unwrap_or_else(|| kind.clone()),
            name: saved.name.clone(),
            agent_type: kind,
            ancestors: saved.ancestors.clone(),
            depth: saved.ancestors.len() + 1,
            limit: None,
            transcript: Some(transcript),
            skill: None,
        };
        let delegator = self.delegator.clone();
        let mut scope = self.scope.clone();
        let inbox = followups.clone();
        let text = prompt.to_owned();
        self.delegator.background.launch(spawn, move |job| {
            scope.interrupt = Some(job.interrupt.clone());
            Box::pin(SESSION_USAGE.scope(
                Some(parent.usage),
                sdk_hooks::with_tool_hooks(parent.hooks, async move {
                    delegator
                        .restore(
                            &scope,
                            &inbox,
                            store,
                            saved,
                            RestoreRun::UserPrompt {
                                message: &text,
                                job,
                            },
                        )
                        .await
                }),
            ))
        })
    }

    fn follow_in_memory(
        &self,
        owner: Followups,
        id: &str,
        prompt: &str,
        (hooks, usage): (Option<sdk_hooks::ToolHooks>, Option<UsageRecorder>),
    ) -> ToolOutput {
        let mut agents = owner.agents.lock().expect("subagent conversations");
        let Some(child) = agents.get(id) else {
            return ToolOutput::error("This subagent is already running.");
        };
        let spawn = background_tasks::Spawn {
            id: id.to_owned(),
            description: child.description.clone(),
            name: child.name.clone(),
            agent_type: child.kind.clone(),
            ancestors: owner.ancestors.clone(),
            depth: owner.ancestors.len() + 1,
            limit: None,
            transcript: None,
            skill: None,
        };
        let delegator = self.delegator.clone();
        self.delegator.background.launch(spawn, |job| {
            let mut child = agents.remove(id).expect("matched subagent");
            let owner = owner.clone();
            let prompt = prompt.to_owned();
            Box::pin(SESSION_USAGE.scope(
                usage,
                sdk_hooks::with_tool_hooks(hooks, async move {
                    let id = job.id.clone();
                    let output = child
                        .followup(
                            &id,
                            &prompt,
                            &delegator,
                            Some(job.interrupt.clone()),
                            Some(job),
                        )
                        .await;
                    owner.insert(id, child);
                    output
                }),
            ))
        })
    }

    pub(crate) fn receive_agent(
        &self,
        (carried, arrival): (
            background_tasks::agent_handoff::Carried,
            background_tasks::agent_handoff::Arrival,
        ),
        shells: Vec<shell_mode::process::Received>,
        hooks: Option<sdk_hooks::ToolHooks>,
        usage: Option<UsageRecorder>,
    ) -> ToolOutput {
        let Some(inbox) = self.scope.followups.clone() else {
            return ToolOutput::error("Saved subagents are unavailable.");
        };
        let Some(store) = inbox.store() else {
            return ToolOutput::error("Saved subagent storage is unavailable.");
        };
        let saved = if carried.teammate.is_some() {
            store.teammate(&carried.id).map(Some)
        } else {
            store
                .matching(&carried.id, &carried.ancestors)
                .map(|mut records| records.pop())
        };
        let saved = match saved {
            Ok(Some(saved)) if saved.ancestors == carried.ancestors => saved,
            Ok(_) => return ToolOutput::error("Missing carried subagent history."),
            Err(error) => {
                return ToolOutput::error(format!("Cannot read carried subagent: {error}"));
            }
        };
        let spec = background_tasks::Spawn {
            transcript: Some(store.transcript(&saved.id)),
            id: saved.id.clone(),
            description: carried.description,
            agent_type: carried.kind,
            name: saved.name.clone(),
            depth: saved.ancestors.len() + 1,
            ancestors: saved.ancestors.clone(),
            limit: None,
            skill: carried.skill,
        };
        let delegator = self.delegator.clone();
        let mut scope = self.scope.clone();
        let start = move |job: background_tasks::Job| {
            scope.interrupt = Some(job.interrupt.clone());
            Box::pin(SESSION_USAGE.scope(
                usage,
                sdk_hooks::with_tool_hooks(hooks, async move {
                    let work = delegator.restore(
                        &scope,
                        &inbox,
                        store,
                        saved,
                        RestoreRun::Carried(CarriedRun {
                            job: job.clone(),
                            arrival,
                            shells,
                        }),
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
        };
        match carried.teammate {
            Some(teammate) => self
                .delegator
                .background
                .receive_teammate(spec, teammate, start),
            None => self.delegator.background.launch(spec, start),
        }
    }

    pub(crate) async fn run(&self, skill: ForkedSkill, cwd: PathBuf) -> ToolOutput {
        self.run_with_id(skill, cwd, None).await
    }

    pub(crate) async fn run_exported(
        &self,
        skill: ForkedSkill,
        cwd: PathBuf,
        id: String,
    ) -> ToolOutput {
        self.run_with_id(skill, cwd, Some(id)).await
    }

    pub(crate) async fn run_exported_agent(
        &self,
        task: DelegatedTask,
        cwd: PathBuf,
        id: String,
        followups: Followups,
    ) -> ToolOutput {
        let mut scope = self.scope.clone();
        scope.followups = Some(followups);
        self.delegator
            .launch(task, cwd, scope, None, Some(ExportedAgent::Tool(id)))
            .await
    }
}

impl SkillRunner {
    pub(crate) async fn resume_exported_agent(
        &self,
        followups: Followups,
        contact: AgentContact,
        message: String,
        on_start: impl FnOnce(&str),
    ) -> ToolOutput {
        let tasks = &self.delegator.background;
        let id = contact.id;
        let spec = background_tasks::Spawn {
            id: id.clone(),
            description: contact.description,
            name: contact.name,
            agent_type: contact.kind,
            ancestors: Vec::new(),
            depth: 1,
            limit: Some(self.delegator.settings.concurrent_subagents()),
            transcript: None,
            skill: None,
        };
        let (completed, result) = tokio::sync::oneshot::channel();
        let delegator = self.delegator.clone();
        let agent_id = id.clone();
        let started = tasks.launch(spec, move |job| {
            Box::pin(async move {
                let mut conversation = followups
                    .agents
                    .lock()
                    .expect("subagent conversations")
                    .remove(&agent_id)
                    .expect("addressable exported agent");
                let followup = conversation.followup(
                    &agent_id,
                    &message,
                    &delegator,
                    Some(job.interrupt.clone()),
                    Some(job),
                );
                let output = noa_code_tools::with_approval(delegator.approve, followup).await;
                followups.insert(agent_id, conversation);
                let _ = completed.send(output.clone());
                output
            })
        });
        if started.is_error {
            return started;
        }
        on_start(&id);
        let output = result.await;
        tasks.wait_for_task(&id).await;
        output.unwrap_or_else(|_| {
            ToolOutput::error("The subagent stopped before returning a result.")
        })
    }

    async fn run_with_id(
        &self,
        skill: ForkedSkill,
        cwd: PathBuf,
        exported_agent_id: Option<String>,
    ) -> ToolOutput {
        let background = exported_agent_id.is_none()
            && skill.background
            && self.delegator.live_background
            && self.scope.model.is_none()
            && !self.delegator.background.running_skill(&skill.origin);
        self.delegator
            .launch(
                DelegatedTask {
                    agent: skill.agent,
                    agent_was_explicit: true,
                    description: format!("Skill /{}", skill.name),
                    name: None,
                    prompt: skill.body,
                    model: skill.model,
                    effort: skill
                        .effort
                        .filter(|effort| settings::EFFORTS.contains(&effort.as_str())),
                    worktree: false,
                    background,
                },
                cwd,
                self.scope.clone(),
                Some(SkillOptions {
                    name: skill.name,
                    origin: skill.origin,
                    disallowed_tools: skill.disallowed_tools,
                    permissions: skill.permissions,
                }),
                exported_agent_id.map(ExportedAgent::Skill),
            )
            .await
    }
}
