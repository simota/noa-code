use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use noa_code_agent::SessionSource;

use crate::cli::Cli;
use crate::paths::working_directory;
use crate::run_exit::fail;
use crate::run_main;
use crate::workspace_trust::trust_background_workspace;
use crate::{
    auto_permission, background_sessions, managed_sessions, print_input, print_output, providers,
    tui, worktree,
};

pub(crate) fn launch_background(cli: &Cli) -> io::Result<()> {
    let arguments = &cli.arguments;
    if cli.background_exec {
        let script = arguments
            .task
            .as_deref()
            .filter(|task| !task.trim().is_empty())
            .ok_or_else(|| io::Error::other("Give a shell command after --bg --exec."))?;
        let cwd = working_directory(arguments.cwd.as_deref())?;
        return background_sessions::launch_shell(
            &cwd,
            arguments.name.as_deref(),
            cli.session_id.as_deref(),
            script,
        );
    }
    let args = std::env::args_os().skip(1).collect();
    println!("{}", launch_background_conversation(cli, args, None)?);
    Ok(())
}

pub(crate) fn dispatch_preloaded(
    args: Vec<OsString>,
    prompt: &str,
    clipboard: Option<&tui::QueuedDraft>,
) -> io::Result<String> {
    let cli = Cli::try_parse_from(background_sessions::original_args(args.clone()))
        .map_err(io::Error::other)?;
    launch_background_conversation(&cli, args, Some((prompt, clipboard)))
}

fn launch_background_conversation(
    cli: &Cli,
    args: Vec<OsString>,
    initial: Option<(&str, Option<&tui::QueuedDraft>)>,
) -> io::Result<String> {
    if managed_sessions::skip_prompt_history() || managed_sessions::child_persistence_disabled() {
        return Err(io::Error::other(
            "Background conversations require session persistence.",
        ));
    }
    let arguments = &cli.arguments;
    if cli.agent_view_dispatch.is_some() && arguments.task.is_none() && initial.is_none() {
        return Err(io::Error::other(
            "Give a prompt to dispatch from Agent View.",
        ));
    }
    if arguments.task_file.as_deref() == Some(Path::new("-")) {
        return Err(io::Error::other(
            "A detached session requires a prompt or a task file path.",
        ));
    }
    if let Some(mut prompt) = arguments.task.clone() {
        let cleanup = tui::prompt_cleanup::clean(&mut prompt, !arguments.disable_slash_commands);
        if let Some(notice) = cleanup.notice() {
            eprintln!("{notice}");
        }
        if !cleanup.ready() {
            return Err(io::Error::other(
                "Enter an explicit prompt before launching a background session.",
            ));
        }
    }
    let target = background_target(&arguments.resume);
    let saved_cwd = target
        .as_deref()
        .map(background_sessions::saved_session)
        .transpose()?
        .flatten()
        .map(|saved| saved.config.cwd);
    let origin = if arguments.cwd.is_none()
        && let Some(id) = target.as_deref()
    {
        background_sessions::origin(id)?.or_else(|| saved_cwd.clone())
    } else {
        None
    };
    let cwd = working_directory(arguments.cwd.as_deref().or(origin.as_deref()))?;
    let gateway_cwd = saved_cwd
        .as_deref()
        .map(|cwd| working_directory(Some(cwd)))
        .transpose()?;
    trust_background_workspace(&cwd, arguments.trust_project_instructions)?;
    let continuing = arguments.resume.is_some() || cli.continue_latest;
    let fork = cli.fork_session || continuing && target.is_none();
    let in_place = target.is_some() && !fork;
    let id = cli
        .session_id
        .clone()
        .or_else(|| target.as_ref().filter(|_| !fork).cloned())
        .map_or_else(managed_sessions::random_session_id, Ok)?;
    let same_conversation = target.as_deref() == Some(id.as_str()) && !arguments.handoff;
    background_sessions::launch(
        background_sessions::Launch {
            cwd: &cwd,
            gateway_cwd: gateway_cwd.as_deref().unwrap_or(&cwd),
            name: arguments.name.as_deref(),
            id: &id,
            fork,
            in_place,
            same_conversation,
        },
        args,
        initial,
    )
}

fn background_target(resume: &Option<Option<PathBuf>>) -> Option<String> {
    resume
        .as_ref()
        .and_then(|target| target.as_deref())
        .and_then(Path::to_str)
        .and_then(|value| managed_sessions::parse_session_id(value).ok())
}

pub(crate) fn run_background(
    id: &str,
    generation: &str,
    fork: bool,
    source_identity: Option<&str>,
    carry_extra_body: bool,
    args: Vec<OsString>,
) -> io::Result<ExitCode> {
    let job = background_sessions::Job::open_run(id, generation)?;
    let args: Vec<_> = background_sessions::original_args(args).collect();
    let mut cli = Cli::try_parse_from(&args).map_err(io::Error::other)?;
    cli.normalize_debug_argument(&args);
    if !cli.background || cli.command.is_some() {
        return Err(io::Error::other("Invalid detached session arguments."));
    }
    if carry_extra_body {
        cli.carried_extra_body = Some(providers::read_extra_body(io::stdin().lock())?);
    }
    if cli.background_exec {
        let script = cli
            .arguments
            .task
            .as_deref()
            .ok_or_else(|| io::Error::other("Missing shell command."))?;
        return job.run_shell(script);
    }
    let target = background_target(&cli.arguments.resume);
    let saved = target
        .as_deref()
        .map(background_sessions::saved_session)
        .transpose()?
        .flatten();
    if target.as_deref() == Some(id) && saved.is_none() {
        cli.arguments.resume = None;
    } else if let Some(target) = target.as_deref()
        && let Some(path) = background_sessions::session_transcript(target)?
    {
        cli.arguments.resume = Some(Some(path));
    }
    if cli.arguments.resume == Some(None) {
        let source =
            managed_sessions::Store::from_environment()?.latest(&job.cwd()?, true, false, false)?;
        let Some(managed_sessions::LatestSession::Saved { path: source, .. }) = source else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "No saved conversation to continue.",
            ));
        };
        cli.arguments.resume = Some(Some(source));
    }
    if let Some(identity) = source_identity.filter(|_| fork) {
        let path = cli
            .arguments
            .resume
            .as_ref()
            .and_then(Option::as_deref)
            .ok_or_else(|| io::Error::other("No source transcript for the foreground copy."))?;
        let source = SessionSource::open_live_fork(path)?;
        if source.storage_identity()? != identity {
            return Err(io::Error::other("The source transcript was replaced."));
        }
        cli.background_fork = Some(source);
    }
    let continuing = cli.arguments.resume.is_some() || cli.continue_latest;
    if fork || !continuing {
        cli.session_id = Some(id.to_owned());
    }
    cli.fork_session |= fork;
    cli.background = false;
    cli.print = true;
    cli.verbose = true;
    cli.include_partial_messages = true;
    cli.replay_user_messages = true;
    cli.input_format = Some(print_input::Format::StreamJson);
    cli.output_format = Some(print_output::Format::StreamJson);
    cli.arguments.permission_prompt_tool = Some("stdio".to_owned());
    let cwd = match (cli.arguments.cwd.take(), saved) {
        (_, Some(saved)) => saved.config.cwd,
        (Some(cwd), None) => cwd,
        (None, None) => job.effective_cwd()?,
    };
    if (!continuing || fork) && cli.arguments.worktree.is_none() {
        let name = format!("background-{id}");
        if let Ok(repository) = worktree::Repository::open(&cwd)
            && (fork || repository.checkout.join(".git").is_dir())
            && (cli.background_fork.is_none() || repository.main_checkout().is_some())
        {
            cli.background_new_checkout = !repository.destination(&name)?.try_exists()?;
            cli.arguments.worktree = Some(Some(name));
        } else if cli
            .background_fork
            .as_ref()
            .is_some_and(|source| source.snapshot().context.worktree.is_some())
        {
            cli.arguments.worktree = Some(Some(name));
        }
    }
    cli.arguments.cwd = Some(cwd);
    if source_identity.is_none() {
        cli.arguments.trust_project_instructions = true;
    }
    cli.background_input = Some(job.input_path());
    cli.carried_plugin_dirs = job.has_carried_plugin_dirs()?;
    if let Some(dirs) = job.restore_idle_plugin_dirs()? {
        cli.arguments.plugin_dir = dirs;
        cli.carried_plugin_dirs = true;
    }
    cli.background_id = Some(id.to_owned());
    if cli.arguments.name.is_none() && !continuing {
        cli.arguments.name = job.provisional_name()?;
    }
    let task = match cli.arguments.task_file.take() {
        Some(path) => Some(std::fs::read_to_string(path)?),
        None => match cli.arguments.task.take() {
            Some(mut prompt) => {
                let cleanup =
                    tui::prompt_cleanup::clean(&mut prompt, !cli.arguments.disable_slash_commands);
                if matches!(cleanup, tui::prompt_cleanup::Cleanup::Review(_)) {
                    return Err(io::Error::other(
                        "Re-enter the cleaned command in an interactive prompt.",
                    ));
                }
                Some(prompt)
            }
            None => None,
        },
    };
    if let Some(task) = task.filter(|task| !task.trim().is_empty()) {
        job.send_prompt(&task)?;
        if cli.agent_view_dispatch.is_some() {
            cli.agent_view_prompt = Some(task);
        }
    } else if cli.agent_view_dispatch.is_some() {
        cli.agent_view_prompt = background_sessions::input_first_text(&job.input_path())?;
    }
    if source_identity.is_some() && !fork {
        cli.background_prompts = job.receive_prompts()?;
        cli.background_fast_mode = job.receive_fast_mode()?;
        cli.background_shells = job.receive_shells()?;
        cli.background_agents = job.receive_agents()?;
        if cli.background_shells.iter().any(|shell| {
            shell
                .ancestors
                .split_last()
                .is_some_and(|(owner, ancestors)| {
                    cli.background_agents
                        .iter()
                        .any(|agent| agent.id == *owner && agent.ancestors != ancestors)
                })
        }) {
            return Err(io::Error::other(
                "A carried Bash task does not match its owner's ancestry.",
            ));
        }
        cli.background_schedules = job.receive_schedules()?;
        cli.background_team = job.receive_team()?;
    }
    let _fresh_destination = if cli.background_restart_empty {
        let destination = managed_sessions::Store::from_environment()?.reserve(Some(id), true)?;
        cli.arguments.session = Some(destination.path().to_owned());
        Some(destination)
    } else {
        None
    };
    job.record_launch_restrictions(
        cli.launch_mode(),
        cli.arguments.settings.last().map(OsString::as_os_str),
        cli.arguments.setting_sources.last().map(String::as_str),
    )?;
    job.run(|| {
        if let Some(identity) = source_identity.filter(|_| !fork) {
            match job.receive_handoff(identity) {
                Ok(session) => {
                    if !cli.background_shells.is_empty() {
                        let mut commits = auto_permission::git_amend::SessionCommits::default();
                        if let Err(error) = managed_sessions::state_directory()
                            .and_then(|state| commits.attach(&state, identity, true))
                        {
                            eprintln!("Cannot restore Git session history: {error}");
                        }
                        for shell in &mut cli.background_shells {
                            shell.git_history = Some(commits.clone());
                        }
                        cli.background_git_history = Some(commits);
                    }
                    cli.background_resume = Some(session);
                }
                Err(error) => {
                    return fail(&format!(
                        "Cannot take over the foreground conversation: {error}"
                    ));
                }
            }
        }
        run_main(cli)
    })
}
