use std::io;
use std::path::PathBuf;

use noa_code_agent::{Agent, Observer, SessionJournal, SessionResume};
use noa_code_core::{Message, StopReason, ToolOutput};
use noa_code_tools::{AgentSource, ReadState, WorktreePaths};

use crate::print_output::SubagentTranscript;
use crate::{background_tasks, mcp, runtime, sdk_hooks, worktree};

use super::child_run::run_child_from;
use super::delegator::{ActiveWorktree, ParentModel};
use super::observer::QuietAgent;
use super::report::{finish_worktree, reviewed_report, target_label};
use super::store::{SavedAgent, SavedRevival, Store};

pub(super) fn resumed_subagent_transcript(parent: Option<&str>) -> Option<Box<SubagentTranscript>> {
    let parent = parent?;
    sdk_hooks::active_tool_hooks()?
        .subagent_output()?
        .start(Some(parent.to_owned()), None, false)
}

#[derive(Clone)]
pub(super) struct Revival {
    pub(super) name: String,
    pub(super) kind: String,
    pub(super) description: String,
    pub(super) profile: Option<String>,
    pub(super) source: AgentSource,
    pub(super) workspace_root: Option<PathBuf>,
    pub(super) cwd: PathBuf,
    pub(super) worktree: Option<WorktreePaths>,
    pub(super) model: ParentModel,
    pub(super) parent_tool_use_id: Option<String>,
    pub(super) history: RevivalHistory,
}

impl Revival {
    pub(super) fn from_saved(store: Store, id: &str) -> io::Result<Option<Self>> {
        let saved = match store.teammate(id) {
            Ok(saved) => saved,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let Some(revival) = saved.revival else {
            return Ok(None);
        };
        let config = noa_code_agent::Session::read(&store.transcript(id))?.config;
        let name = saved
            .name
            .ok_or_else(|| io::Error::other("The saved teammate has no name."))?;
        let kind = config
            .agent
            .ok_or_else(|| io::Error::other("The saved teammate has no agent type."))?
            .name;
        Ok(Some(Self {
            name,
            profile: revival.explicit_profile.then(|| kind.clone()),
            kind,
            description: revival.description,
            source: revival.source,
            workspace_root: revival.workspace_root,
            cwd: config.cwd,
            worktree: saved.worktree.map(|recorded| WorktreePaths {
                origin: recorded.origin,
                root: recorded.root,
            }),
            model: ParentModel {
                model: config.model,
                effort: config.effort,
                explicit_effort: saved.explicit_effort,
            },
            parent_tool_use_id: saved.parent_tool_use_id,
            history: RevivalHistory::Saved(store),
        }))
    }

    pub(super) fn saved_metadata(&self) -> SavedRevival {
        SavedRevival {
            description: self.description.chars().take(1000).collect(),
            explicit_profile: self.profile.is_some(),
            source: self.source,
            workspace_root: self.workspace_root.clone(),
        }
    }
}

#[derive(Clone)]
pub(super) enum RevivalHistory {
    Saved(Store),
    Memory(MemoryRevival),
}

#[derive(Clone, Default)]
pub(super) struct MemoryRevival {
    pub(super) history: runtime::History,
    pub(super) reads: ReadState,
    pub(super) worktree: Option<worktree::RecordedCheckout>,
}

pub(super) fn revival_prompt(observer: &QuietAgent, history: &[Message]) -> String {
    let job = observer.job.as_ref().expect("resumed teammate");
    if let Some(transcript) = job.teammate_transcript() {
        for message in history {
            transcript.message(message);
        }
    }
    job.take_messages(false).join("\n\n")
}

pub(super) async fn run_reopened(
    agent: &Agent,
    kind: &str,
    (store, mut saved, session): (Store, SavedAgent, SessionResume),
    (lease, observer, connections): (
        Option<ActiveWorktree>,
        QuietAgent,
        Option<mcp::ProfileConnections>,
    ),
) -> ToolOutput {
    let mut session = match session.activate() {
        Ok(session) => session,
        Err(error) => {
            drop(connections);
            let (note, _) = finish_worktree(lease, false).await;
            return ToolOutput::error(format!("Cannot activate teammate history: {error}{note}"));
        }
    };
    let history = (std::mem::take(&mut session.messages), session.stop.take());
    let prompt = revival_prompt(&observer, &history.0);
    run_saved(
        agent,
        &mut saved,
        kind,
        Some(&prompt),
        history,
        (&store, &mut session.into_journal()),
        (lease, observer, connections),
    )
    .await
}

pub(super) async fn run_saved(
    agent: &Agent,
    saved: &mut SavedAgent,
    kind: &str,
    message: Option<&str>,
    (history, stop): runtime::History,
    (store, journal): (&Store, &mut SessionJournal),
    (lease, mut observer, connections): (
        Option<ActiveWorktree>,
        QuietAgent,
        Option<mcp::ProfileConnections>,
    ),
) -> ToolOutput {
    let tasks = observer.tasks.clone();
    let interrupt = observer.interrupt();
    let finishing_job = observer.job.clone();
    let read_state = match store.load_read_state(&saved.id) {
        Ok(state) => state,
        Err(error) => {
            drop(connections);
            let (note, _) = finish_worktree(lease, false).await;
            return ToolOutput::error(format!("Cannot load subagent read history: {error}{note}"));
        }
    };
    observer.read_state = read_state.clone();
    if let Some(arrival) = observer.arrival.take()
        && interrupt
            .as_ref()
            .expect("carried subagent interrupt")
            .until(arrival.wait())
            .await
            != Some(true)
    {
        drop(connections);
        let (note, _) = finish_worktree(lease, false).await;
        return ToolOutput::error(format!(
            "A subagent in this handoff group could not be restored.{note}"
        ));
    }
    let handoff = observer
        .job
        .as_ref()
        .filter(|job| !job.is_teammate() || tasks.team_session_id().is_some())
        .and_then(|job| job.handoff.clone());
    if let Some(control) = &handoff {
        observer.handoff = Some((control.clone(), store.clone()));
        control.enable();
    }
    let outcome = run_child_from(
        agent,
        message,
        (Some(&saved.id), kind),
        (history, stop),
        observer,
        Some(journal),
    )
    .await;
    drop(connections);
    if handoff
        .as_ref()
        .is_some_and(|control| control.transferred())
    {
        return ToolOutput::ok("Subagent continued in the background session.");
    }
    let checkpoint = outcome.as_ref().map_or(Ok(()), |outcome| {
        match outcome.stop {
            StopReason::Interrupted => journal.interrupt(),
            StopReason::ContextExceeded => journal.context_exceeded(),
            _ => Ok(()),
        }
        .and_then(|()| store.save_read_state(&saved.id, &read_state))
    });
    let (note, removed) = finish_worktree(
        lease,
        checkpoint.is_ok()
            && outcome
                .as_ref()
                .is_ok_and(|outcome| outcome.stop == StopReason::EndTurn)
            && !tasks.has_child_shells(&saved.id),
    )
    .await;
    let target = format!("{}{note}", target_label(&saved.id, saved.name.as_deref()));
    let user_stopped = finishing_job
        .as_ref()
        .is_some_and(background_tasks::Job::finish_subagent);
    saved.user_stopped |= user_stopped;
    if removed {
        saved
            .worktree
            .as_mut()
            .expect("removed recorded worktree")
            .mark_removed();
    }
    if (removed || user_stopped)
        && let Err(error) = store.update(saved)
    {
        return ToolOutput::error(format!("Cannot save subagent state{target}\n\n{error}"));
    }
    if let Err(error) = checkpoint {
        return ToolOutput::error(format!("Cannot save subagent {kind}{target}\n\n{error}"));
    }
    match outcome {
        Ok(outcome) => {
            reviewed_report(&agent.cx.cwd, kind, &target, &outcome, interrupt.as_ref()).await
        }
        Err(error) => ToolOutput::error(format!("Subagent {kind} failed{target}\n\n{error}")),
    }
}
