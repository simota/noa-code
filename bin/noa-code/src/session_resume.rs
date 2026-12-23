use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Parser;
use noa_code_agent::SessionResume;

use crate::cli::{Cli, Command, parse_setting_sources};
use crate::launch_model::resolve_execution_model;
use crate::paths::{claude_config_dir, missing_session_workspace, working_directory};
use crate::sdk_hooks::EndReason;
use crate::session_picker::{pick_saved_session, pick_session};
use crate::settings::DirectorySettings;
use crate::workspace_trust::saved_workspace_trust;
use crate::{
    background_sessions, background_tasks, managed_sessions, mcp, peer_messaging, sessions,
    settings, tui, worktree,
};

pub(crate) fn select_session(
    store: &managed_sessions::Store,
    cwd: &Path,
    choice: &Path,
) -> io::Result<managed_sessions::Selection> {
    let name = choice
        .to_str()
        .ok_or_else(|| io::Error::other("session ID or name must be UTF-8"))?;
    store.select(cwd, name)
}

pub(crate) fn transcript_path(path: &Path) -> bool {
    path.is_absolute()
        || path.starts_with(".")
        || path.starts_with("..")
        || path
            .extension()
            .is_some_and(|extension| extension == "jsonl")
        || path.is_file()
}

pub(crate) fn finish_attachment(
    outcome: background_sessions::AttachOutcome,
    verbose: bool,
    mode: settings::LaunchMode,
) -> io::Result<()> {
    let background_sessions::AttachOutcome::Detached(selection) = outcome else {
        return Err(io::Error::other("This session has no saved transcript."));
    };
    if let Some(id) = selection {
        tui::agent_view::run(
            None,
            tui::agent_view::Dispatch::default().with_verbose(verbose),
            mode,
            tui::agent_view::Start::Detached(&id),
        )?;
    }
    Ok(())
}

pub(crate) fn select_pull_request_session(
    cli: &mut Cli,
    filter: &background_sessions::links::PullRequestFilter,
) -> io::Result<bool> {
    use background_sessions::links::PullRequestFilter;

    if cli.launch_mode().print || !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Err(io::Error::other(
            "--from-pr requires an interactive terminal",
        ));
    }
    let cwd = working_directory(cli.arguments.cwd.as_deref())?;
    let repository = matches!(filter, PullRequestFilter::Number(_))
        .then(|| worktree::Repository::open(&cwd).ok())
        .flatten();
    let background = background_sessions::pull_request_sessions(filter)?;
    let mut paths: std::collections::BTreeSet<_> = managed_sessions::Store::from_environment()?
        .paths(true)?
        .into_iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect();
    paths.extend(background.keys().cloned());
    let mut candidates: Vec<_> = paths
        .into_iter()
        .filter_map(sessions::Entry::read)
        .filter(|entry| {
            (!matches!(filter, PullRequestFilter::Number(_))
                || entry.saved.config.cwd == cwd
                || repository
                    .as_ref()
                    .is_some_and(|repo| repo.contains_directory(&entry.saved.config.cwd)))
                && (background.get(&entry.path).is_some_and(|job| job.linked)
                    || filter.matches_saved(&entry.saved))
        })
        .collect();
    candidates.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    if candidates.is_empty() {
        eprintln!("No saved conversations linked to that pull request.");
        return Ok(false);
    }
    let rich = !cli.arguments.plain && !cli.ax_screen_reader && tui::available();
    let Some(index) = pick_saved_session(&candidates, rich, false)? else {
        return Ok(false);
    };
    let entry = candidates.swap_remove(index);
    if cli.arguments.task.is_none()
        && cli.arguments.task_file.is_none()
        && cli.arguments.worktree.is_none()
        && cli.arguments.session.is_none()
        && cli.session_id.is_none()
        && !cli.fork_session
        && let Some(target) = background
            .get(&entry.path)
            .and_then(|job| job.active.clone())
    {
        cli.command = Some(Command::Attach {
            target,
            verbose: cli.verbose,
        });
    } else {
        cli.arguments.cwd = Some(entry.saved.config.cwd);
        cli.arguments.resume = Some(Some(entry.path));
        cli.resume_from_picker = true;
    }
    Ok(true)
}

pub(crate) fn choose_resume_session(
    cwd: &Path,
    choice: Option<&Path>,
    rich: bool,
    current: Option<(
        &noa_code_agent::SessionJournal,
        Option<&peer_messaging::Session>,
    )>,
) -> io::Result<Option<PathBuf>> {
    let Some(choice) = choice else {
        return pick_session(
            &managed_sessions::Store::from_environment()?,
            cwd,
            rich,
            None,
            current,
        );
    };
    let path = cwd.join(choice);
    if path.is_file() || transcript_path(choice) {
        return Ok(Some(path));
    }
    match select_session(&managed_sessions::Store::from_environment()?, cwd, choice)? {
        managed_sessions::Selection::Found(path) => Ok(Some(path)),
        managed_sessions::Selection::Ambiguous(_) => Err(io::Error::other(
            "Several sessions have that name. Run /resume to choose one.",
        )),
    }
}

pub(crate) fn attach_command(target: &background_sessions::Job) -> io::Error {
    let id = target.id();
    io::Error::other(format!(
        "Session {id} is running in the background. Run `noa-code attach {id}` to open it."
    ))
}

pub(crate) async fn resume_saved_session(
    path: &Path,
    options: &[OsString],
    context: &noa_code_tools::ContextFiles,
    (previous_cwd, directories): (&Path, &DirectorySettings),
    (background, state): (&background_tasks::Tasks, &sessions::ConversationState),
    (previous_model, current_permission): (Option<&str>, &str),
) -> io::Result<()> {
    let saved = SessionResume::open(path)?;
    let config = &saved.snapshot().config;
    let missing_workspace = missing_session_workspace(saved.snapshot())?;
    let cwd = if missing_workspace {
        working_directory(Some(previous_cwd))?
    } else {
        working_directory(Some(&config.cwd))?
    };
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command.arg("repl").arg("--resume").arg(path).args(options);
    command
        .arg("--resume-from-permission")
        .arg(current_permission);
    state.carry_visited_transcripts(&mut command);
    for directory in context.explicit_workspace_directories() {
        command.arg("--approved-directory").arg(directory);
    }
    if missing_workspace {
        command.current_dir(&cwd);
    }
    if let Some(model) = previous_model {
        command.arg(format!("--resume-from-model={model}"));
    }
    let cli = Cli::try_parse_from(std::iter::once(command.get_program()).chain(command.get_args()))
        .map_err(|_| io::Error::other("Invalid arguments for resuming the session"))?;
    let mode = cli.launch_mode();
    if !mode.bare {
        let Some(Command::Repl(arguments)) = cli.command else {
            unreachable!("resume launches the repl");
        };
        let sources = parse_setting_sources(arguments.setting_sources.last().map(String::as_str))
            .map_err(io::Error::other)?;
        let explicit = arguments
            .settings
            .last()
            .map(|value| settings::read_override(value))
            .transpose()
            .map_err(io::Error::other)?;
        let parent = cli
            .managed_settings
            .as_deref()
            .and_then(settings::managed::ParentSettings::from_argument)
            .map(Arc::new);
        let policy = settings::managed::PluginPolicy::read_with_parent(
            Path::new(settings::managed::DIRECTORY),
            parent,
        )?;
        let config_home = claude_config_dir();
        let mut settings = settings::Settings::load_for_launch(
            &cwd,
            config_home.as_deref(),
            mode.setting_sources(sources),
            explicit,
            policy,
            mode,
        )
        .map_err(io::Error::other)?;
        settings.trusted_workspace_gateway = arguments.trust_project_instructions
            || saved_workspace_trust(&cwd, config_home.as_deref());
        let model = if config.provider == "anthropic" {
            settings
                .resume_model(&config.model, arguments.model.as_deref(), |_, _| {})
                .map_err(io::Error::other)?
        } else {
            arguments.model
        };
        let model_directory = if missing_workspace { &config.cwd } else { &cwd };
        let (selection, _) =
            resolve_execution_model(Some(config), model_directory, None, model, None, false)
                .map_err(io::Error::other)?;
        selection
            .backend
            .api_for(Some(&settings))
            .map_err(io::Error::other)?;
    }
    drop(saved);
    background.prepare_mcp_session_switch().await;
    directories
        .end_session(previous_cwd, EndReason::Resume)
        .await;
    state.journal.checkpoint_session_time()?;
    mcp::tasks::attach_handoff(&mut command, &background.mcp_session_handoff()?)?;
    background.close_team();
    let stdio = noa_code_tools::mcp::shutdown_stdio().await;
    let error = crate::tui::command_output::replace_process(&mut command);
    drop(stdio);
    drop(command);
    if let Err(error) = background.rebind_team(|| directories.ensure_hook_session()) {
        eprintln!("Cannot reopen the agent team: {error}");
    }
    Err(error)
}
