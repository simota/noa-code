use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_core::StopReason;

use super::arguments::{LaunchArguments, LaunchOptions};
use super::options::LaunchCli;
use super::session_opening::{SessionIdentity, SessionOpening};
use crate::run_exit::fail;
use crate::session_start::SessionStart;
use crate::{background_sessions, background_tasks, settings, tool_selection, worktree};

pub(super) struct SessionScope {
    pub(super) missed_wakeup: bool,
    pub(super) record_wakeups: bool,
    pub(super) legacy_tasks: bool,
    pub(super) launch_directories: Vec<(PathBuf, PathBuf)>,
    pub(super) added_directories: Vec<PathBuf>,
}

pub(super) struct ScopeContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) arguments: &'a mut LaunchArguments,
    pub(super) cli: &'a mut LaunchCli,
    pub(super) identity: &'a SessionIdentity,
    pub(super) opening: &'a SessionOpening,
    pub(super) start: &'a SessionStart<'a>,
    pub(super) settings: &'a mut settings::Settings,
    pub(super) tool_selection: &'a tool_selection::Selection,
    pub(super) custom_worktree: &'a Option<worktree::hooks::Launch>,
    pub(super) background: &'a background_tasks::Tasks,
}

pub(super) fn prepare_session_scope(context: ScopeContext<'_>) -> Result<SessionScope, ExitCode> {
    let ScopeContext {
        options,
        arguments,
        cli,
        identity,
        opening,
        start,
        settings,
        tool_selection,
        custom_worktree,
        background,
    } = context;
    let LaunchOptions {
        instruction_sources,
        safe_mode,
        ref claude_config,
        explorer,
        slash_commands,
        interactive,
        restricted,
        ref add_dir,
        ..
    } = *options;
    let foreground_handoff = identity.foreground_handoff;
    let cwd = &opening.cwd;
    let loop_defaults = (instruction_sources.project && !safe_mode)
        .then(|| {
            let root = noa_code_tools::project_root(cwd);
            (root.to_owned(), root.join(".claude/loop.md"))
        })
        .into_iter()
        .chain(
            claude_config
                .as_ref()
                .filter(|_| instruction_sources.user && !safe_mode)
                .map(|root| (root.clone(), root.join("loop.md"))),
        )
        .collect();
    background.schedules().configure(
        !explorer && settings.schedules_enabled(),
        slash_commands && settings.bundled_loop_enabled(),
        (interactive || cli.background_input.is_some()) && settings.loop_keepalive(),
        loop_defaults,
    );
    let mut missed_wakeup = false;
    let record_wakeups = cli.background_input.is_some();
    let carried_schedules = cli.background_schedules.take();
    if !safe_mode
        && !restricted
        && let SessionStart::InPlace(saved) = &start
    {
        let saved = saved.snapshot();
        let schedules = background.schedules();
        if record_wakeups {
            let paused = saved.stop == Some(StopReason::Continue)
                && saved.context.remaining_model_requests.is_some();
            missed_wakeup = schedules.restore_background(
                carried_schedules
                    .as_deref()
                    .unwrap_or(&saved.context.scheduled_tasks),
                foreground_handoff,
                paused,
            );
        } else {
            schedules.restore(&saved.context.scheduled_tasks);
        }
    }
    if let Some(saved) = start.continuing_snapshot() {
        background
            .checklist()
            .restore(saved.context.task_list.clone());
    }
    if !explorer
        && let Some(id) = settings
            .model_environment("CLAUDE_CODE_TASK_LIST_ID")
            .filter(|id| !id.is_empty())
        && let Err(error) = background.checklist().share(&id)
    {
        return Err(fail(&format!("cannot open the task list: {error}")));
    }
    let legacy_tasks = settings
        .model_environment("CLAUDE_CODE_ENABLE_TASKS")
        .as_deref()
        == Some("0");
    background.checklist().set_legacy(legacy_tasks);
    if !tool_selection.denied_rules().is_empty()
        && let Err(error) = Arc::get_mut(&mut settings.permissions)
            .expect("CLI permissions are configured before tools")
            .add_settings(
                cwd,
                cwd,
                false,
                serde_json::json!({
                    "permissions":{"deny":tool_selection.denied_rules()}
                })
                .as_object()
                .expect("CLI permission rules"),
            )
    {
        return Err(fail(error));
    }
    let verified = if let Some(custom) = custom_worktree.as_ref() {
        custom.verify().map(|()| Some(custom.root().to_owned()))
    } else {
        worktree::verify_location(cwd)
    };
    let worktree_root = match verified {
        Ok(root) => root,
        Err(error) => return Err(fail(&format!("cannot verify worktree isolation: {error}"))),
    };
    if let Err(error) = background_sessions::save_cwd(cli.background_input.as_deref(), cwd) {
        return Err(fail(&format!(
            "cannot record background working directory: {error}"
        )));
    }
    if cli.background_new_checkout
        && let (Some(input), Some(root)) = (cli.background_input.as_deref(), &worktree_root)
        && let Err(error) = background_sessions::save_checkout(input, root)
    {
        return Err(fail(&format!("cannot record background worktree: {error}")));
    }
    if let Some(root) = worktree_root {
        Arc::get_mut(&mut settings.permissions)
            .expect("worktree permissions are configured before tools")
            .restrict_worktree(root);
    }
    let launch_directories =
        settings.add_directories(cwd, add_dir.iter().map(PathBuf::as_path), interactive);
    let mut added_directories = Vec::new();
    for (_, directory) in &launch_directories {
        if !added_directories.contains(directory) {
            added_directories.push(directory.clone());
        }
    }
    for directory in std::mem::take(&mut arguments.approved_directory) {
        match settings.permissions.restore_directory(cwd, &directory) {
            Ok(()) if directory != *cwd && !added_directories.contains(&directory) => {
                added_directories.push(directory)
            }
            Err(error) => eprintln!("noa-code: cannot restore directory {directory:?}: {error}"),
            Ok(()) => {}
        }
    }
    Ok(SessionScope {
        missed_wakeup,
        record_wakeups,
        legacy_tasks,
        launch_directories,
        added_directories,
    })
}
