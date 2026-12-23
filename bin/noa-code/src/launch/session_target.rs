use std::path::PathBuf;
use std::process::ExitCode;

use noa_code_agent::normalize_session_name;

use super::arguments::{LaunchArguments, LaunchOptions};
use super::options::LaunchCli;
use super::resume_selection::{self, ResumeSelectionContext};
use super::worktree_entry::{self, WorktreeEntryContext, WorktreeSettings};
use crate::run_exit::fail;
use crate::session_resume::transcript_path;
use crate::{managed_sessions, tui, worktree};

pub(super) struct SessionTarget {
    pub(super) worktree_session_id: Option<String>,
    pub(super) status_worktree: Option<tui::StatusWorktree>,
    pub(super) requested_worktree: Option<PathBuf>,
    pub(super) cwd: Option<PathBuf>,
    pub(super) store: Option<managed_sessions::Store>,
    pub(super) explicit_resume: bool,
    pub(super) resume: Option<PathBuf>,
    pub(super) name: Option<String>,
}

pub(super) async fn find_session_target(
    options: &LaunchOptions,
    arguments: &mut LaunchArguments,
    cli: &mut LaunchCli,
    worktree_settings: &WorktreeSettings<'_>,
    custom_worktree: &mut Option<worktree::hooks::Launch>,
) -> Result<SessionTarget, ExitCode> {
    let mut worktree_session_id = None;
    let mut status_worktree = None;
    let pane_launcher = match arguments
        .tmux
        .take()
        .filter(|_| cli.worktree_pane_root.is_none())
    {
        Some(mode) => match worktree::pane::Launcher::check(mode).await {
            Ok(launcher) => Some(launcher),
            Err(error) => return Err(fail(&error.to_string())),
        },
        None => None,
    };
    let requested_worktree = worktree_entry::enter_requested_worktree(WorktreeEntryContext {
        options,
        cli,
        custom_worktree,
        cwd: &arguments.cwd,
        load_worktree_settings: worktree_settings,
        pane_launcher: &pane_launcher,
        resume: &arguments.resume,
        session_path: &arguments.session_path,
        status_worktree: &mut status_worktree,
        worktree_session_id: &mut worktree_session_id,
    })
    .await?;
    if let (Some(launcher), Some(root)) = (pane_launcher, &requested_worktree) {
        let binding = custom_worktree.take();
        let custom = binding
            .as_ref()
            .zip(worktree_session_id.as_deref())
            .map(|(binding, id)| (&binding.worktree, id));
        return Err(match launcher.open(root, custom).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => fail(&format!("cannot launch worktree pane: {error}")),
        });
    }
    let cwd = requested_worktree.clone().or(arguments.cwd.take());
    let resume = arguments.resume.take();
    let use_catalog = cli.continue_latest
        || resume
            .as_ref()
            .is_some_and(|choice| choice.as_deref().is_none_or(|path| !transcript_path(path)));
    let store = if options.automatic_storage || use_catalog {
        match managed_sessions::Store::from_environment() {
            Ok(store) => Some(store),
            Err(error) => return Err(fail(&error.to_string())),
        }
    } else {
        None
    };
    let explicit_resume = resume.is_some();
    let resume = resume_selection::select_resume(ResumeSelectionContext {
        options,
        cli,
        cwd: &cwd,
        explicit_resume,
        managed_plugins: worktree_settings.managed_plugins,
        resume,
        store: &store,
        task: &arguments.task,
        use_catalog,
    })?;
    let name = match arguments
        .name
        .as_deref()
        .map(normalize_session_name)
        .transpose()
    {
        Ok(name) => name,
        Err(error) => return Err(fail(&error.to_string())),
    };
    Ok(SessionTarget {
        worktree_session_id,
        status_worktree,
        requested_worktree,
        cwd,
        store,
        explicit_resume,
        resume,
        name,
    })
}
