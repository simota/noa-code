use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex};

use noa_code_agent::{MessageLog, SessionJournal, SessionResume, SharedTool};
use noa_code_core::ToolOutput;
use noa_code_tools::WorktreePaths;

use crate::{background_tasks, shutdown, worktree};

use super::super::delegator::Delegator;
use super::super::report::finish_worktree;
use super::super::store::{SavedAgent, Store};
use super::conversation::ConversationFork;

pub(in crate::agent_profiles) struct ForkWorktree {
    pub(in crate::agent_profiles) delegator: Arc<Delegator>,
    pub(in crate::agent_profiles) parent: Option<WorktreePaths>,
}

pub(in crate::agent_profiles) enum ForkAction {
    Start(Option<ForkWorktree>),
    Resume(Arc<Delegator>),
}

#[derive(Default)]
pub(in crate::agent_profiles) struct ForkResumes(
    pub(in crate::agent_profiles) Mutex<BTreeMap<String, ForkRun>>,
);

impl ForkResumes {
    pub(in crate::agent_profiles) fn matching(
        &self,
        target: &str,
        id: Option<&str>,
    ) -> Vec<String> {
        self.0
            .lock()
            .expect("conversation forks")
            .iter()
            .filter(|(candidate, fork)| {
                id.map_or(fork.name.as_deref() == Some(target), |id| *candidate == id)
            })
            .take(2)
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub(in crate::agent_profiles) fn resume(
        self: &Arc<Self>,
        id: &str,
        message: &str,
        delegator: &Arc<Delegator>,
        from_user: bool,
    ) -> ToolOutput {
        let mut forks = self.0.lock().expect("conversation forks");
        let Some(fork) = forks.get(id) else {
            return ToolOutput::error("The conversation fork is no longer idle.");
        };
        if !from_user && fork.user_stopped {
            return cancelled_fork();
        }
        if !from_user && !delegator.settings.permissions.permits_agent("fork") {
            return ToolOutput::rejected("Conversation forks are denied by the active settings.");
        }
        let spec = fork.spawn(id.to_owned(), None);
        let tasks = delegator.background.clone();
        let shutdown = delegator.shutdown.clone();
        let resumes = self.clone();
        let action = ForkAction::Resume(delegator.clone());
        delegator.background.launch(spec, |job| {
            let fork = forks.remove(id).expect("matched conversation fork");
            Box::pin(fork.run(message.to_owned(), job, (tasks, shutdown, resumes), action))
        })
    }
}

pub(in crate::agent_profiles) struct ForkRun {
    pub(in crate::agent_profiles) conversation: ConversationFork,
    pub(in crate::agent_profiles) description: String,
    pub(in crate::agent_profiles) name: Option<String>,
    pub(in crate::agent_profiles) store: Option<Store>,
    pub(in crate::agent_profiles) checkout: Option<ForkCheckout>,
    pub(in crate::agent_profiles) user_stopped: bool,
}

pub(in crate::agent_profiles) fn cancelled_fork() -> ToolOutput {
    ToolOutput::rejected(
        "The user cancelled this fork. It can be resumed from its transcript in /tasks.",
    )
}

pub(in crate::agent_profiles) fn cancelled_subagent() -> ToolOutput {
    ToolOutput::rejected(
        "The user cancelled this subagent. It can be resumed from its transcript in /tasks.",
    )
}

pub(in crate::agent_profiles) struct ForkCheckout {
    pub(in crate::agent_profiles) recorded: worktree::RecordedCheckout,
    pub(in crate::agent_profiles) tools: Arc<[SharedTool]>,
}

impl ForkRun {
    pub(in crate::agent_profiles) fn spawn(
        &self,
        id: String,
        limit: Option<usize>,
    ) -> background_tasks::Spawn {
        background_tasks::Spawn {
            transcript: self.store.as_ref().map(|store| store.transcript(&id)),
            id,
            description: self.description.clone(),
            name: self.name.clone(),
            agent_type: "fork".into(),
            ancestors: Vec::new(),
            depth: 1,
            limit,
            skill: None,
        }
    }

    pub(in crate::agent_profiles) async fn run(
        mut self,
        prompt: String,
        job: background_tasks::Job,
        (tasks, shutdown, resumes): (
            background_tasks::Tasks,
            Option<shutdown::Recording>,
            Arc<ForkResumes>,
        ),
        action: ForkAction,
    ) -> ToolOutput {
        let (mut output, resumable) = self
            .run_attempt(prompt, &job, tasks, shutdown, action)
            .await;
        let stopped_by_user = job.finish_subagent();
        if resumable {
            if stopped_by_user && !self.user_stopped {
                self.user_stopped = true;
                if let Err(error) = self.save_checkpoint(&job.id) {
                    output.content.push_str(&format!(
                        "\nCannot save the cancellation of this fork: {error}"
                    ));
                    output.is_error = true;
                }
            }
            resumes
                .0
                .lock()
                .expect("conversation forks")
                .insert(job.id, self);
        }
        output
    }

    async fn run_attempt(
        &mut self,
        mut prompt: String,
        job: &background_tasks::Job,
        tasks: background_tasks::Tasks,
        shutdown: Option<shutdown::Recording>,
        action: ForkAction,
    ) -> (ToolOutput, bool) {
        let resumed = matches!(action, ForkAction::Resume(_));
        if job.interrupt.requested() && !matches!(action, ForkAction::Start(None)) {
            return (
                ToolOutput::error("The conversation fork was stopped before it started."),
                resumed,
            );
        }
        let lease = match action {
            ForkAction::Start(Some(isolation)) => {
                let (paths, checkout) = match isolation
                    .delegator
                    .create_worktree(
                        self.conversation.agent.cx.cwd.clone(),
                        isolation.parent.as_ref(),
                    )
                    .await
                {
                    Ok(worktree) => worktree,
                    Err(output) => return (output, false),
                };
                let recorded = match checkout.checkout.record(&paths.origin) {
                    Ok(recorded) => recorded,
                    Err(error) => {
                        let (note, _) = finish_worktree(Some(checkout), false).await;
                        return (
                            ToolOutput::error(format!(
                                "Cannot record the fork's worktree: {error}{note}"
                            )),
                            false,
                        );
                    }
                };
                prompt = format!(
                    "This fork's working directory is the isolated Git worktree {:?}. Work inside that checkout.\n\n{prompt}",
                    paths.root,
                );
                let inherited = std::mem::take(&mut self.conversation.agent.tools)
                    .into_iter()
                    .map(SharedTool::from)
                    .collect();
                let tools = isolation
                    .delegator
                    .worktree_tools(inherited, &paths, true)
                    .into();
                self.conversation
                    .bind_worktree(&isolation.delegator, &paths, job, &tools);
                self.checkout = Some(ForkCheckout { recorded, tools });
                Some(checkout)
            }
            ForkAction::Resume(delegator) => {
                if let Some(ForkCheckout { recorded, tools }) = &mut self.checkout {
                    match delegator.acquire_worktree(recorded).await {
                        Ok(checkout) => {
                            let paths = WorktreePaths {
                                origin: recorded.origin.clone(),
                                root: recorded.root.clone(),
                            };
                            self.conversation
                                .bind_worktree(&delegator, &paths, job, tools);
                            Some(checkout)
                        }
                        Err(output) => return (output, true),
                    }
                } else {
                    let cwd = &self.conversation.agent.cx.cwd;
                    if !cwd.canonicalize().is_ok_and(|path| path == *cwd) {
                        return (
                            ToolOutput::error(
                                "The fork's original working directory is unavailable.",
                            ),
                            true,
                        );
                    }
                    self.conversation.skill_shell = delegator.skill_shell(None);
                    None
                }
            }
            ForkAction::Start(None) => None,
        };
        let mut journal = match self.open_journal(&job.id, resumed) {
            Ok(journal) => journal,
            Err(error) => {
                let (note, _) = finish_worktree(lease, false).await;
                return (
                    ToolOutput::error(format!("Cannot open the fork's history: {error}{note}")),
                    resumed,
                );
            }
        };
        if resumed && (self.checkout.is_some() || self.user_stopped) {
            let was_stopped = std::mem::take(&mut self.user_stopped);
            if let Err(error) = self.save_checkpoint(&job.id) {
                self.user_stopped = was_stopped;
                let (note, _) = finish_worktree(lease, false).await;
                return (
                    ToolOutput::error(format!(
                        "Cannot save the fork's resume state: {error}{note}"
                    )),
                    true,
                );
            }
        }
        let (mut output, recorded) = self
            .conversation
            .run_child(
                &prompt,
                job.clone(),
                tasks.clone(),
                shutdown,
                &mut journal,
                self.name.as_deref(),
            )
            .await;
        let reads_saved = self.store.as_ref().map_or(Ok(()), |store| {
            store.save_read_state(&job.id, &self.conversation.read_state)
        });
        let completed = reads_saved.is_ok()
            && !output.is_error
            && !job.interrupt.requested()
            && !tasks.has_child_shells(&job.id);
        let (note, removed) = finish_worktree(lease, completed).await;
        let mut saved = reads_saved;
        if removed && let Some(checkout) = &mut self.checkout {
            checkout.recorded.mark_removed();
            saved = self.save_checkpoint(&job.id);
        }
        if let Err(error) = saved {
            output = ToolOutput::error(format!("Cannot save the fork's checkpoint: {error}"));
        }
        output.content.push_str(&note);
        let persistent = journal.path().is_some();
        if persistent {
            self.conversation.history = (Vec::new(), None);
            self.conversation.compaction = None;
        }
        (output, resumed || recorded || persistent)
    }

    fn open_journal(&mut self, id: &str, resumed: bool) -> io::Result<SessionJournal> {
        let mut journal = match &self.store {
            Some(store) if resumed => {
                let session = SessionResume::open(&store.transcript(id))?;
                let snapshot = session.snapshot();
                self.conversation.history = (snapshot.messages.clone(), snapshot.stop.clone());
                return session
                    .activate()
                    .map(noa_code_agent::Session::into_journal);
            }
            Some(store) => match self.saved_metadata(id) {
                Some(saved) => store.create(&saved, self.conversation.config.clone())?,
                None => store.create_fork(id, self.conversation.config.clone())?,
            },
            None => SessionJournal::default(),
        };
        let (history, stop) = &self.conversation.history;
        for (index, message) in history.iter().enumerate() {
            let stop = (index + 1 == history.len())
                .then_some(stop.as_ref())
                .flatten();
            journal.append(message, stop)?;
        }
        if let Some(compaction) = &self.conversation.compaction {
            journal.record_automatic_compaction(compaction)?;
        }
        Ok(journal)
    }

    fn saved_metadata(&self, id: &str) -> Option<SavedAgent> {
        Some(SavedAgent {
            id: id.to_owned(),
            name: self.name.clone(),
            teammate: false,
            ancestors: Vec::new(),
            max_turns: self.conversation.agent.max_turns,
            auto_compact_window: None,
            explicit_effort: None,
            policy: self.conversation.policy?,
            worktree: self
                .checkout
                .as_ref()
                .map(|checkout| checkout.recorded.clone()),
            mcp: None,
            revival: None,
            fork_description: Some(self.description.clone()),
            parent_tool_use_id: self.conversation.parent_tool_use_id.clone(),
            description: None,
            user_stopped: self.user_stopped,
        })
    }

    fn save_checkpoint(&self, id: &str) -> io::Result<()> {
        if let Some(store) = &self.store
            && let Some(saved) = self.saved_metadata(id)
        {
            store.update(&saved)?;
        }
        Ok(())
    }
}
