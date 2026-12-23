use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex, Weak};

use noa_code_agent::{Agent, AgentMessage, Interrupt, Outcome, SessionJournal};
use noa_code_core::{Message, StopReason, ToolOutput};
use noa_code_tools::{Approval, PermissionRules, ReadState, WorktreePaths};

use crate::{background_tasks, worktree};

use super::child_run::run_child;
use super::child_skill::ChildSkillModel;
use super::delegator::Delegator;
use super::forks::ForkResumes;
use super::observer::QuietAgent;
use super::profile_context::apply_memory_prompt;
use super::report::{finish_worktree, reviewed_report, target_label};
use super::revival::{Revival, resumed_subagent_transcript};
use super::store::{McpProfile, Store};
use super::teammate_tools::readonly_tool;

#[derive(Clone, Default)]
pub(crate) struct Followups {
    pub(super) agents: Arc<Mutex<BTreeMap<String, ChildConversation>>>,
    pub(super) revivals: Arc<Mutex<BTreeMap<String, Revival>>>,
    pub(super) directory: Arc<Mutex<Option<Store>>>,
    pub(super) forks: Arc<Mutex<Weak<ForkResumes>>>,
    pub(super) ancestors: Vec<String>,
}

pub(crate) struct AgentContact {
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) description: String,
    pub(crate) kind: String,
}

pub(crate) async fn authorize_message(
    rules: &PermissionRules,
    approve: Approval,
    message: AgentMessage,
) -> Result<AgentMessage, ToolOutput> {
    let Some(replacement) = rules
        .authorize_send_message(approve, &message.permission_input())
        .await?
    else {
        return Ok(message);
    };
    let message = AgentMessage::parse(&replacement.input)?;
    match rules.review_send_message_rewrite(&replacement).await? {
        Some(input) => AgentMessage::parse(&input),
        None => Ok(message),
    }
}

pub(super) struct ChildConversation {
    pub(super) kind: String,
    pub(super) name: Option<String>,
    pub(super) description: String,
    pub(super) parent_tool_use_id: Option<String>,
    pub(super) agent: Agent,
    pub(super) skill_model: Option<ChildSkillModel>,
    pub(super) children: Option<Followups>,
    pub(super) worktree: Option<worktree::RecordedCheckout>,
    pub(super) mcp: Option<McpProfile>,
    pub(super) plan: bool,
    pub(super) messages: Vec<Message>,
    pub(super) stop: Option<StopReason>,
    pub(super) read_state: ReadState,
    pub(super) user_stopped: bool,
}

impl ChildConversation {
    pub(super) async fn record(
        &mut self,
        id: &str,
        worktree_note: &str,
        outcome: Outcome,
        interrupt: Option<&Interrupt>,
    ) -> ToolOutput {
        let output = reviewed_report(
            &self.agent.cx.cwd,
            &self.kind,
            &format!("{}{worktree_note}", target_label(id, self.name.as_deref())),
            &outcome,
            interrupt,
        )
        .await;
        self.messages = outcome.messages;
        self.stop = Some(outcome.stop);
        output
    }

    pub(super) async fn followup(
        &mut self,
        id: &str,
        message: &str,
        delegator: &Delegator,
        interrupt: Option<Interrupt>,
        job: Option<background_tasks::Job>,
    ) -> ToolOutput {
        let rules = &delegator.settings.permissions;
        if let Err(outcome) = rules.authorize_agent(&self.kind, delegator.approve) {
            return outcome;
        }
        if rules.planning()
            && self.agent.tools.iter().any(|tool| {
                let name = tool.spec().name;
                !readonly_tool(&name) && !matches!(name.as_str(), "Agent" | "SendMessage")
            })
        {
            return ToolOutput::error(
                "This subagent's original tools are unavailable in plan mode.",
            );
        }
        let cwd = &self.agent.cx.cwd;
        let lease = if let Some(recorded) = &mut self.worktree {
            match delegator.acquire_worktree(recorded).await {
                Ok(lease) => Some(lease),
                Err(error) => return error,
            }
        } else {
            if !cwd.canonicalize().is_ok_and(|resolved| resolved == *cwd) {
                return ToolOutput::error(
                    "The subagent's original working directory is unavailable.",
                );
            }
            None
        };
        let connections = match delegator
            .reconnect_profile(
                &self.kind,
                self.mcp.as_ref(),
                &mut self.agent,
                self.worktree.is_some(),
                self.plan,
                interrupt.as_ref(),
            )
            .await
        {
            Ok(connections) => connections,
            Err(error) => {
                let (note, _) = finish_worktree(lease, false).await;
                return ToolOutput::error(format!("{error}{note}"));
            }
        };
        let origin = self
            .worktree
            .as_ref()
            .map_or(self.agent.cx.cwd.as_path(), |recorded| &recorded.origin);
        let memory = apply_memory_prompt(
            &self.agent,
            rules,
            delegator.resumed_memory(origin, &self.kind),
        );
        self.user_stopped = false;
        let worktree = self.worktree.as_ref().map(|recorded| WorktreePaths {
            origin: recorded.origin.clone(),
            root: recorded.root.clone(),
        });
        let mut observer = QuietAgent::new(
            interrupt.clone(),
            job.clone(),
            self.plan,
            delegator.background.clone(),
            delegator.shutdown.clone(),
        )
        .with_read_state(self.read_state.clone())
        .with_memory(memory)
        .with_skill_model(self.skill_model.clone())
        .with_skill_shell(delegator.skill_shell(worktree.as_ref()))
        .with_usage_context(delegator, connections.as_ref())
        .with_profile_hooks(
            delegator
                .catalog
                .resumed_profile_hooks(&self.kind, &rules.additional_directories()),
        );
        observer.subagent_transcript =
            resumed_subagent_transcript(self.parent_tool_use_id.as_deref());
        let outcome = run_child(
            &self.agent,
            message,
            (Some(id), &self.kind),
            (self.messages.clone(), self.stop.clone()),
            observer,
            None,
        )
        .await;
        drop(connections);
        if let Some(binding) = &self.mcp {
            self.agent
                .tools
                .retain(|tool| !binding.tools.contains(&tool.spec().name));
        }
        let completed = outcome
            .as_ref()
            .is_ok_and(|outcome| outcome.stop == StopReason::EndTurn)
            && !delegator.background.has_child_shells(id);
        let (note, removed) = finish_worktree(lease, completed).await;
        if removed && let Some(binding) = &mut self.worktree {
            binding.mark_removed();
        }
        self.user_stopped = job
            .as_ref()
            .is_some_and(background_tasks::Job::finish_subagent);
        match outcome {
            Ok(outcome) => self.record(id, &note, outcome, interrupt.as_ref()).await,
            Err(error) => ToolOutput::error(format!("Cannot resume subagent {id}: {error}{note}")),
        }
    }
}

impl Followups {
    pub(crate) fn contacts(&self) -> Vec<AgentContact> {
        self.agents
            .lock()
            .expect("subagent conversations")
            .iter()
            .filter(|(_, agent)| !agent.user_stopped)
            .map(|(id, agent)| AgentContact {
                id: id.clone(),
                name: agent.name.clone(),
                description: agent.description.clone(),
                kind: agent.kind.clone(),
            })
            .collect()
    }

    pub(crate) fn saved_subagent_tasks(&self) -> io::Result<Vec<background_tasks::SubagentTask>> {
        let Some(store) = self.store() else {
            return Ok(Vec::new());
        };
        let mut tasks: Vec<_> = store
            .saved_subagents()?
            .into_iter()
            .map(|saved| {
                let label = saved
                    .name
                    .or(saved.fork_description)
                    .or(saved.description)
                    .unwrap_or_else(|| saved.id.clone());
                background_tasks::SubagentTask {
                    transcript: background_tasks::TaskTranscript::Saved(
                        store.transcript(&saved.id),
                    ),
                    id: saved.id,
                    label,
                    status: "saved",
                }
            })
            .collect();
        tasks.sort_by(|a, b| (&a.label, &a.id).cmp(&(&b.label, &b.id)));
        Ok(tasks)
    }

    pub(crate) fn clear(&self) {
        self.agents.lock().expect("subagent conversations").clear();
        self.revivals.lock().expect("teammate revivals").clear();
        *self.directory.lock().expect("subagent storage") = None;
        if let Some(forks) = self.forks() {
            forks.0.lock().expect("conversation forks").clear();
        }
    }

    pub(super) fn forks(&self) -> Option<Arc<ForkResumes>> {
        self.forks.lock().expect("conversation forks").upgrade()
    }

    pub(super) fn revival(&self, id: &str) -> Option<Revival> {
        self.revivals
            .lock()
            .expect("teammate revivals")
            .get(id)
            .cloned()
    }

    pub(super) fn record_revival(&self, id: String, revival: Revival) {
        let mut revivals = self.revivals.lock().expect("teammate revivals");
        revivals.retain(|other, record| other == &id || record.name != revival.name);
        revivals.insert(id, revival);
    }

    pub(crate) fn set_storage(&self, journal: &SessionJournal) -> io::Result<()> {
        let next = Store::for_journal(journal);
        *self.directory.lock().expect("subagent storage") = next.as_ref().ok().cloned().flatten();
        next.map(|_| ())
    }

    pub(super) fn store(&self) -> Option<Store> {
        self.directory.lock().expect("subagent storage").clone()
    }

    pub(super) fn child(&self, id: &str) -> Self {
        let mut ancestors = self.ancestors.clone();
        ancestors.push(id.into());
        Self {
            ancestors,
            directory: self.directory.clone(),
            ..Self::default()
        }
    }

    pub(super) fn find(
        &self,
        id: Option<&str>,
        name: &str,
        matches: &mut Vec<(Self, String)>,
    ) -> bool {
        let agents = self.agents.lock().expect("subagent conversations");
        for (candidate, conversation) in agents.iter() {
            if id.map_or(conversation.name.as_deref() == Some(name), |id| {
                id == candidate
            }) {
                matches.push((self.clone(), candidate.clone()));
            }
            if matches.len() >= 2
                || id.is_some() && !matches.is_empty()
                || conversation
                    .children
                    .as_ref()
                    .is_some_and(|children| children.find(id, name, matches))
            {
                return true;
            }
        }
        false
    }

    pub(super) fn insert(&self, id: String, conversation: ChildConversation) {
        self.agents
            .lock()
            .expect("subagent conversations")
            .insert(id, conversation);
    }
}
