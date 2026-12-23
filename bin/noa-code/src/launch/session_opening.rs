use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use noa_code_agent::{CONVERSATION_CLOSED, SessionConfig, is_conversation_ended};

use super::arguments::{LaunchArguments, LaunchOptions};
use super::options::LaunchCli;
use super::session_target::SessionTarget;
use super::worktree_entry::WorktreeSettings;
use crate::launch_model::handoff_brief;
use crate::paths::{missing_session_workspace, working_directory};
use crate::run_exit::fail;
use crate::session_start::SessionStart;
use crate::{
    background_tasks, managed_sessions, print_output, sdk_hooks, sessions, settings, worktree,
};

pub(super) struct SessionIdentity {
    pub(super) print_id: Option<String>,
    pub(super) _fork_destination: Option<managed_sessions::Destination>,
    pub(super) session_path: Option<PathBuf>,
    pub(super) foreground_copy: bool,
    pub(super) foreground_handoff: bool,
}

pub(super) struct SessionOutput {
    pub(super) structured_output: Option<print_output::Output>,
    pub(super) save_next: bool,
    pub(super) first_session_id: Option<String>,
}

pub(super) struct SessionOpening {
    pub(super) relocated_copy: bool,
    pub(super) cwd: PathBuf,
    pub(super) custom_rebind: bool,
    pub(super) recover_workspace: bool,
    pub(super) original_config: Option<SessionConfig>,
    pub(super) pending_handoff: Option<String>,
    pub(super) launch_source: sdk_hooks::StartSource,
    pub(super) eval_history: Option<Vec<noa_code_core::Message>>,
    pub(super) closed_at_start: bool,
}

fn requested_id<'a>(
    cli: &'a LaunchCli,
    print_id: Option<&'a str>,
    target: &'a SessionTarget,
) -> Option<&'a str> {
    cli.session_id
        .as_deref()
        .or(print_id)
        .or(target.worktree_session_id.as_deref())
}

pub(super) fn reserve_session(
    options: &LaunchOptions,
    arguments: &mut LaunchArguments,
    cli: &LaunchCli,
    target: &SessionTarget,
    background: &background_tasks::Tasks,
) -> Result<(SessionIdentity, SessionOutput), ExitCode> {
    let LaunchOptions {
        print,
        format,
        handoff,
        automatic_storage,
        deny_unanswered_permissions,
        ..
    } = *options;
    let SessionTarget {
        ref worktree_session_id,
        ref store,
        ref resume,
        ..
    } = *target;
    let print_id = if format != print_output::Format::Text {
        let reused = resume
            .as_deref()
            .filter(|_| !cli.fork_session && !handoff && arguments.session_path.is_none());
        let id = cli
            .background_id
            .clone()
            .or_else(|| cli.session_id.clone())
            .or_else(|| worktree_session_id.clone())
            .or_else(|| reused.and_then(managed_sessions::id_from_transcript));
        match id.map_or_else(managed_sessions::random_session_id, Ok) {
            Ok(id) => Some(id),
            Err(error) => {
                return Err(fail(&format!("cannot generate a session ID: {error}")));
            }
        }
    } else {
        None
    };
    let requested_id = requested_id(cli, print_id.as_deref(), target);
    let structured_output = print_id.as_ref().map(|id| {
        print_output::Output::new(
            io::stdout(),
            format,
            cli.verbose,
            cli.include_partial_messages,
            id.clone(),
        )
        .with_launch_metadata(std::env::current_dir().ok(), arguments.flag_betas.clone())
        .with_permission_denials(deny_unanswered_permissions)
        .with_spend(background.spend().clone())
    });
    let fork_destination = match store {
        Some(store)
            if cli.fork_session
                && resume.is_some()
                && arguments.session_path.is_none()
                && automatic_storage =>
        {
            match store.reserve(requested_id, print) {
                Ok(destination) => Some(destination),
                Err(error) => {
                    return Err(fail(&format!("cannot create a forked session: {error}")));
                }
            }
        }
        _ => None,
    };
    let session_path = arguments.session_path.take().or_else(|| {
        fork_destination
            .as_ref()
            .map(|destination| destination.path().to_owned())
    });
    let save_next = automatic_storage && (resume.is_none() || handoff) && session_path.is_none();
    let first_session_id = requested_id
        .filter(|_| session_path.is_none() && (resume.is_none() || handoff))
        .map(str::to_owned);
    let foreground_copy = cli.background_fork.is_some();
    let foreground_handoff = cli.background_schedules.is_some();
    Ok((
        SessionIdentity {
            print_id,
            _fork_destination: fork_destination,
            session_path,
            foreground_copy,
            foreground_handoff,
        },
        SessionOutput {
            structured_output,
            save_next,
            first_session_id,
        },
    ))
}

pub(super) struct OpeningContext<'a, 'b> {
    pub(super) options: &'b LaunchOptions,
    pub(super) cli: &'b mut LaunchCli,
    pub(super) target: &'b SessionTarget,
    pub(super) resume: Option<&'a Path>,
    pub(super) identity: &'b SessionIdentity,
    pub(super) session_path: Option<&'a Path>,
    pub(super) worktree_settings: &'b WorktreeSettings<'b>,
    pub(super) background: &'b background_tasks::Tasks,
    pub(super) custom_worktree: &'b mut Option<worktree::hooks::Launch>,
}

pub(super) async fn open_session<'a>(
    context: OpeningContext<'a, '_>,
) -> Result<(SessionOpening, SessionStart<'a>), ExitCode> {
    let OpeningContext {
        options,
        cli,
        target,
        resume,
        identity,
        session_path,
        worktree_settings,
        background,
        custom_worktree,
    } = context;
    let LaunchOptions {
        print,
        interactive,
        interactive_terminal,
        handoff,
        move_session,
        automatic_storage,
        trust_project_instructions,
        mode,
        ..
    } = *options;
    let SessionTarget {
        ref requested_worktree,
        ref cwd,
        explicit_resume,
        ..
    } = *target;
    let SessionIdentity {
        ref print_id,
        foreground_copy,
        ..
    } = *identity;
    let prepared = if let Some(session) = cli.background_resume.take() {
        if resume != Some(session.path()) {
            return Err(fail(
                "The background transcript does not match the foreground conversation.",
            ));
        }
        Ok(SessionStart::InPlace(session))
    } else if let Some(source) = cli.background_fork.take() {
        match session_path {
            Some(destination) => Ok(SessionStart::Fork(source, destination)),
            None => Err("No destination transcript for the foreground copy.".into()),
        }
    } else {
        SessionStart::prepare(
            resume,
            session_path,
            handoff,
            cli.no_session_persistence,
            cli.fork_session,
        )
    };
    let start = match prepared {
        Ok(input) => input,
        Err(error) => return Err(fail(&error)),
    };
    let closed_at_start = start
        .continuing_snapshot()
        .and_then(|saved| saved.stop.as_ref())
        .is_some_and(is_conversation_ended);
    if closed_at_start && !interactive {
        return Err(fail(CONVERSATION_CLOSED));
    }
    if let Some(saved) = start.continuing_snapshot() {
        background.spend().restore(&saved.context.recorded_usage);
    }
    let eval_history = match cli
        .eval_history
        .as_deref()
        .map(sessions::load_eval_history)
        .transpose()
    {
        Ok(history) => history,
        Err(error) => return Err(fail(&format!("Cannot load eval history: {error}"))),
    };
    let launch_source = match &start {
        SessionStart::Fresh if eval_history.is_some() => sdk_hooks::StartSource::Resume,
        SessionStart::Fresh | SessionStart::Handoff(_) => sdk_hooks::StartSource::Startup,
        SessionStart::Fork(..) => sdk_hooks::StartSource::Fork,
        SessionStart::Detached(_) if cli.fork_session => sdk_hooks::StartSource::Fork,
        SessionStart::InPlace(_) | SessionStart::Detached(_) => sdk_hooks::StartSource::Resume,
    };
    let pending_handoff = match &start {
        SessionStart::Handoff(source) => {
            let saved = source.snapshot();
            Some(handoff_brief(
                &saved.messages,
                saved.stop.as_ref(),
                &saved.task_inputs,
            ))
        }
        _ => None,
    };
    let original_config = start.config().cloned();
    let saved_config = original_config.as_ref();
    let recover_workspace = if interactive
        && !print
        && explicit_resume
        && requested_worktree.is_none()
        && !move_session
        && !handoff
        && cli.background_input.is_none()
        && let Some(saved) = start.continuing_snapshot()
    {
        match missing_session_workspace(saved) {
            Ok(missing) => missing,
            Err(error) => {
                return Err(fail(&format!(
                    "cannot check the saved working directory: {error}"
                )));
            }
        }
    } else {
        false
    };
    let saved_worktree = match &start {
        SessionStart::Handoff(source) => Some(source.snapshot()),
        _ => start.continuing_snapshot(),
    }
    .and_then(|saved| saved.context.worktree.clone());
    if custom_worktree.is_none()
        && !foreground_copy
        && !recover_workspace
        && let Some(worktree) = saved_worktree
    {
        if let Err(error) = worktree::hooks::verify_binding(&worktree) {
            return Err(fail(&format!("cannot resume the saved worktree: {error}")));
        }
        let project = settings::repository_worktree(&worktree.origin).unwrap_or(&worktree.origin);
        let settings = match worktree_settings.load(project, mode).await {
            Ok(settings) => settings,
            Err(error) => return Err(fail(&error)),
        };
        if !settings.permissions.permits_context_file(&worktree.root) {
            return Err(fail(
                "the saved worktree directory is denied by the active settings",
            ));
        }
        if let Err(error) = settings.directories.start_session(
            session_path.or(resume),
            requested_id(cli, print_id.as_deref(), target),
            automatic_storage,
            print,
        ) {
            return Err(fail(&format!("cannot prepare worktree hooks: {error}")));
        }
        *custom_worktree = Some(worktree::hooks::Launch::restore(
            worktree,
            settings.directories,
        ));
    }
    let custom_rebind = !handoff
        && requested_worktree.is_some()
        && custom_worktree.is_some()
        && saved_config.is_some_and(|config| requested_worktree.as_ref() != Some(&config.cwd));
    if move_session
        && (!matches!(start, SessionStart::InPlace(..))
            || !interactive_terminal
            || !io::stderr().is_terminal()
            || !trust_project_instructions)
    {
        return Err(fail(
            "moving a saved session requires an interactive terminal and a trusted destination",
        ));
    }
    if let Some(config) = saved_config
        && let Some(worktree) = requested_worktree
        && &config.cwd != worktree
        && !custom_rebind
        && !cli.fork_session
        && !handoff
    {
        return Err(fail("the saved session belongs to a different worktree"));
    }
    let cwd = cwd.as_deref().or_else(|| {
        saved_config
            .filter(|_| !recover_workspace)
            .map(|config| config.cwd.as_path())
    });
    let cwd = match working_directory(cwd) {
        Ok(resolved) if move_session && cwd.is_some_and(|cwd| cwd != resolved) => {
            return Err(fail(
                "the destination no longer resolves to the approved directory",
            ));
        }
        Ok(resolved)
            if cwd.and_then(worktree::location).is_some()
                && cwd.is_some_and(|cwd| cwd.is_absolute() && cwd != resolved) =>
        {
            return Err(fail(
                "the saved worktree path no longer resolves to its original checkout",
            ));
        }
        Ok(cwd) => cwd,
        Err(e) => return Err(fail(&format!("bad working directory: {e}"))),
    };
    let relocated_copy = foreground_copy && saved_config.is_some_and(|config| config.cwd != cwd);
    if let Some(custom) = custom_worktree.as_ref()
        && !cwd.starts_with(custom.root())
    {
        return Err(fail("directory is outside the saved worktree"));
    }
    Ok((
        SessionOpening {
            relocated_copy,
            cwd,
            custom_rebind,
            recover_workspace,
            original_config,
            pending_handoff,
            launch_source,
            eval_history,
            closed_at_start,
        },
        start,
    ))
}
