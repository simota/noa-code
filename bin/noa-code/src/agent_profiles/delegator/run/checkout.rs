use std::path::{Path, PathBuf};

use noa_code_agent::{DelegatedTask, SessionResume, SharedTool};
use noa_code_core::ToolOutput;
use noa_code_tools::{PermissionMode, WorktreePaths};

use crate::managed_sessions::random_session_id;
use crate::worktree::RecordedCheckout;

use super::super::super::followups::Followups;
use super::super::super::report::finish_worktree;
use super::super::super::revival::{Revival, RevivalHistory};
use super::super::super::store::{SavedAgent, Store};
use super::super::{ActiveWorktree, Delegator};

pub(super) type Reopened = (Store, SavedAgent, SessionResume);

pub(super) type Checkout = (
    PathBuf,
    Vec<SharedTool>,
    Option<WorktreePaths>,
    Option<ActiveWorktree>,
);

impl Delegator {
    pub(super) fn reopen_teammate(
        &self,
        revival: Option<&Revival>,
        job_id: Option<&str>,
        cwd: &Path,
        (model, effort): (&str, &str),
        task: &DelegatedTask,
    ) -> Result<Option<Reopened>, ToolOutput> {
        let Some(RevivalHistory::Saved(store)) = revival.map(|record| &record.history) else {
            return Ok(None);
        };
        let id = job_id.expect("revived teammate ID");
        let (saved, session) = store.reopen_teammate(id).map_err(|error| {
            ToolOutput::error(format!("Cannot reopen teammate history: {error}"))
        })?;
        let config = &session.snapshot().config;
        if config.cwd != cwd
            || config.provider != self.backend.name()
            || config.model != model
            || config.effort != effort
            || saved.name != task.name
            || config
                .agent
                .as_ref()
                .is_none_or(|profile| profile.name != task.agent)
        {
            return Err(ToolOutput::error(
                "The saved history does not match this teammate.",
            ));
        }
        Ok(Some((store.clone(), saved, session)))
    }

    pub(super) async fn subagent_checkout(
        &self,
        revival: Option<&Revival>,
        (reopened, recorded): (&mut Option<Reopened>, &mut Option<RecordedCheckout>),
        own_worktree: bool,
        cwd: PathBuf,
        inherited: Vec<SharedTool>,
        parent_worktree: Option<WorktreePaths>,
    ) -> Result<Checkout, ToolOutput> {
        let binding = reopened
            .as_mut()
            .map_or(recorded, |(_, saved, _)| &mut saved.worktree);
        if let Some(paths) = revival.and_then(|revival| revival.worktree.clone()) {
            let Some(binding) = binding
                .as_mut()
                .filter(|binding| binding.root == paths.root && binding.origin == paths.origin)
            else {
                return Err(ToolOutput::error(
                    "The saved worktree does not match this teammate.",
                ));
            };
            let temporary = self.acquire_worktree(binding).await?;
            if let Some((store, saved, _)) = reopened.as_ref()
                && let Err(error) = store.update(saved)
            {
                let (note, _) = finish_worktree(Some(temporary), false).await;
                return Err(ToolOutput::error(format!(
                    "Cannot save subagent worktree state: {error}{note}"
                )));
            }
            let tools = self.worktree_tools(inherited, &paths, false);
            Ok((paths.root.clone(), tools, Some(paths), Some(temporary)))
        } else if binding.is_some() {
            Err(ToolOutput::error(
                "The saved worktree does not match this teammate.",
            ))
        } else if own_worktree {
            if self.settings.permissions.sandbox_mode(self.permissions) == PermissionMode::ReadOnly
            {
                return Err(ToolOutput::error(
                    "Cannot create a subagent worktree in read-only mode.",
                ));
            }
            let (paths, temporary) = self.create_worktree(cwd, parent_worktree.as_ref()).await?;
            let tools = self.worktree_tools(inherited, &paths, false);
            Ok((paths.root.clone(), tools, Some(paths), Some(temporary)))
        } else {
            Ok((cwd, inherited, parent_worktree, None))
        }
    }
}

pub(super) async fn assign_followup(
    followups: Option<Followups>,
    exported_id: Option<String>,
    job_id: Option<String>,
    revived: bool,
    worktree: Option<&WorktreePaths>,
    temporary: &mut Option<ActiveWorktree>,
    recorded: &mut Option<RecordedCheckout>,
) -> Result<Option<(Followups, String)>, ToolOutput> {
    let Some(inbox) = followups.filter(|_| worktree.is_none() || temporary.is_some()) else {
        return Ok(None);
    };
    match exported_id.or(job_id).map_or_else(random_session_id, Ok) {
        Ok(id) => {
            if let Some(lease) = temporary.as_ref()
                && !revived
            {
                let paths = worktree.expect("isolated worktree");
                match lease.checkout.record(&paths.origin) {
                    Ok(binding) => *recorded = Some(binding),
                    Err(error) => {
                        let (note, _) = finish_worktree(temporary.take(), false).await;
                        return Err(ToolOutput::error(format!(
                            "Cannot register subagent worktree: {error}{note}"
                        )));
                    }
                }
            }
            Ok(Some((inbox, id)))
        }
        Err(error) => {
            let (note, _) = finish_worktree(temporary.take(), false).await;
            Err(ToolOutput::error(format!(
                "Cannot assign a subagent ID: {error}{note}"
            )))
        }
    }
}
