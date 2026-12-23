use std::io;
use std::path::Path;
use std::process::ExitCode;

use noa_code_agent::InstructionSources;

mod activity;
mod agent_profiles;
mod api_key_helper;
mod approval_dialog;
mod auto_permission;
mod background_launch;
mod background_sessions;
mod background_tasks;
mod brief;
mod cli;
mod code_mode;
mod compaction_report;
mod config_controls;
mod configured_hooks;
mod consents;
mod console_login;
mod context_view;
mod conversation;
mod credentials;
mod custom_headers_helper;
mod doctor;
mod file_mentions;
mod file_suggestion;
mod first_routing;
#[cfg(test)]
mod forked_child;
mod gateway_models;
mod goal;
mod goal_command;
mod heapdump;
mod ide;
mod import_config;
mod js_sandbox;
mod launch;
mod launch_model;
mod lsp;
mod managed_sessions;
mod mcp;
mod model_access;
mod model_controls;
mod model_diagnostics;
mod model_switch_hooks;
mod model_worker;
mod mods;
mod nonblocking_stdout;
mod output_styles;
mod paths;
mod peer_messaging;
mod permission_controls;
mod plugin_reload;
mod plugins;
mod print_input;
mod print_notices;
mod print_output;
mod print_wait;
mod private_config;
mod process_wrapper;
mod profile;
mod prompt_input;
mod prompt_loop;
mod prompt_options;
mod prompt_suggestions;
mod prompt_turn;
mod providers;
mod pty;
mod purge;
mod push_notification;
mod recap;
mod release_notes;
mod restart;
mod review;
mod routing;
mod run_exit;
mod runtime;
mod scheduled_tasks;
mod sdk_file;
mod sdk_hooks;
mod session_picker;
mod session_resume;
mod session_start;
mod session_status;
mod session_title;
mod sessions;
mod settings;
mod setup_wizards;
mod shell_mode;
mod shutdown;
mod side_questions;
mod startup_files;
mod startup_input;
mod statusline_setup;
mod task_hooks;
mod task_list;
mod team_panes;
mod telemetry;
mod tool_selection;
mod tui;
mod updates;
mod usage_view;
mod wall_clock;
mod web_tools;
mod workers;
mod workflows;
mod workspace_move;
mod workspace_trust;
mod worktree;

use sdk_hooks::EndReason;

use approval_dialog::terminal_reply;
use background_launch::{dispatch_preloaded, launch_background, run_background};
use cli::{Cli, Command, parse_cli, parse_mode, parse_setting_sources};
use conversation::background_prompt;
use launch::run_cli;
use paths::{claude_config_dir, working_directory};
use plugin_reload::{PluginInstall, PluginReload, plugin_menu};
use print_notices::{LocalPrintNotice, local_print_notice, write_print_report};
use prompt_options::{PromptOptions, append_prompt};
use prompt_turn::ForegroundDestination;
use run_exit::fail;
use session_resume::{
    attach_command, choose_resume_session, finish_attachment, select_pull_request_session,
};
#[cfg(test)]
use session_status::custom_headers_row;
use session_status::session_model_status;
use startup_input::sdk_transcript_path;
use workspace_trust::trust_background_workspace;

fn main() -> ExitCode {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(js_sandbox::WORKER_ARG)) {
        return ExitCode::from(u8::try_from(js_sandbox::worker_main()).unwrap_or(1));
    }
    nonblocking_stdout::install();
    mcp::place_global_config_in_home();
    let mut cli = parse_cli();
    if let Some(descriptor) = cli.daemon_schedule_lease {
        if let Err(error) =
            background_sessions::daemon::prepare_schedule_worker(descriptor, cli.launch_mode().bare)
        {
            return fail(&error);
        }
        cli.arguments.trust_project_instructions = true;
    }
    let arguments = match &cli.command {
        Some(Command::Exec(arguments) | Command::Repl(arguments)) => arguments,
        _ => &cli.arguments,
    };
    if arguments.tmux.is_some() {
        if cli.background || cli.from_pr.is_some() {
            return fail("--tmux cannot be used with --bg or --from-pr");
        }
        if cli.input_format == Some(print_input::Format::StreamJson)
            || arguments.task_file.as_deref() == Some(Path::new("-"))
        {
            return fail("--tmux reads input in the new pane. Pass a prompt or a task file path.");
        }
    } else if cli.worktree_pane_root.is_some() {
        return fail("invalid worktree pane launch");
    }
    if let Some(filter) = cli.from_pr.take() {
        match select_pull_request_session(&mut cli, &filter) {
            Ok(true) => {}
            Ok(false) => return ExitCode::SUCCESS,
            Err(error) => return fail(&error.to_string()),
        }
    }
    if matches!(cli.command, Some(Command::WorkspaceMoveRelay)) {
        return workspace_move::relay()
            .map_or_else(|error| fail(&error.to_string()), |()| ExitCode::SUCCESS);
    }
    if let Some(pipe) = cli.workspace_move_pipe.take() {
        match pipe.receive() {
            Ok(approval) => {
                cli.approved_workspace = Some(approval.directory);
                cli.carried_extra_body = approval.extra_body;
            }
            Err(error) => {
                return fail(&format!(
                    "cannot receive working directory settings: {error}"
                ));
            }
        }
    }
    if let Some(descriptor) = cli.mcp_task_handoff.take() {
        match mcp::tasks::receive_handoff(descriptor) {
            Ok(carried) => cli.carried_mcp_tasks = carried,
            Err(error) => eprintln!("Cannot receive MCP tasks for resume: {error}"),
        }
    }
    if let Some(Command::BashProcessWorker { directory }) = &cli.command {
        return shell_mode::run_process_worker(directory)
            .map_or_else(|error| fail(&error.to_string()), |()| ExitCode::SUCCESS);
    }
    if let Some(Command::BackgroundSupervisor {
        generation,
        hosted,
        supervisor_log_file,
        supervisor_configuration_file,
        supervisor_foreground,
    }) = &cli.command
    {
        return background_sessions::daemon::run(
            generation,
            *hosted,
            supervisor_log_file.clone(),
            supervisor_configuration_file.clone(),
            *supervisor_foreground,
        )
        .unwrap_or_else(|error| fail(&error.to_string()));
    }
    if let Some(Command::BackgroundSupervisorHost { generation }) = &cli.command {
        return background_sessions::daemon::run_host(generation)
            .unwrap_or_else(|error| fail(&error.to_string()));
    }
    if let Some(Command::Daemon(arguments)) = &cli.command {
        return background_sessions::daemon::execute(arguments)
            .unwrap_or_else(|error| fail(&error.to_string()));
    }
    if cli.background {
        return launch_background(&cli)
            .map_or_else(|error| fail(&error.to_string()), |()| ExitCode::SUCCESS);
    }
    if let Some(Command::BackgroundWorker {
        id,
        generation,
        supervise,
        fork,
        source_identity,
        carry_extra_body,
        args,
    }) = cli
        .command
        .take_if(|command| matches!(command, Command::BackgroundWorker { .. }))
    {
        let result = if supervise {
            background_sessions::supervise_worker(
                &id,
                &generation,
                fork,
                source_identity.as_deref(),
                carry_extra_body,
                args,
            )
        } else {
            run_background(
                &id,
                &generation,
                fork,
                source_identity.as_deref(),
                carry_extra_body,
                args,
            )
        };
        return result.unwrap_or_else(|error| fail(&error.to_string()));
    }
    if matches!(cli.command, Some(Command::TeamModelWorker)) {
        return match model_worker::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => fail(&error.to_string()),
        };
    }
    run_main(cli)
}

#[tokio::main]
async fn run_main(mut cli: Cli) -> ExitCode {
    use tokio::io::AsyncReadExt;

    let mode = cli.launch_mode();
    let verbose = cli.verbose;
    let print = mode.print;
    let interactive_worktree = !print && matches!(&cli.command, None | Some(Command::Repl(_)));
    let background = background_tasks::Tasks::with_budget(
        cli.max_budget_usd,
        cli.background_input
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf),
    );
    for shell in std::mem::take(&mut cli.background_shells) {
        if shell
            .ancestors
            .last()
            .is_some_and(|owner| cli.background_agents.iter().any(|agent| agent.id == *owner))
        {
            cli.background_shells.push(shell);
        } else {
            background.receive_shell(shell);
        }
    }
    let mut session_end = None;
    let mut active_telemetry = None;
    let mut stream = None;
    let recording = shutdown::Recording::default();
    let plugin_install = PluginInstall::default();
    let mut terminated = false;
    let mut interrupted_turns = Vec::new();
    let mut terminated_processes = None;
    let mut custom_worktree = None;
    let mut foreground_destination = None;
    let mut plugin_archives = Vec::new();
    let work = async {
        let status = run_cli(
            cli,
            Path::new(settings::managed::DIRECTORY),
            &background,
            &mut session_end,
            &mut stream,
            (&recording, &plugin_install),
            (
                &mut custom_worktree,
                &mut foreground_destination,
                &mut plugin_archives,
                &mut active_telemetry,
            ),
        )
        .await;
        plugin_install.finish(status != ExitCode::SUCCESS).await;
        status
    };
    let status = if print {
        let mut signals = match shutdown::listen() {
            Ok(signals) => signals,
            Err(error) => return fail(&format!("cannot listen for SIGTERM: {error}")),
        };
        tokio::pin!(work);
        tokio::select! {
            biased;
            result = signals.read_u8() => {
                if let Err(error) = result {
                    return fail(&format!("cannot receive SIGTERM: {error}"));
                }
                terminated = true;
                shutdown::TerminatedProcesses::prepare();
                interrupted_turns = recording.terminate();
                let _stdio = noa_code_tools::mcp::shutdown_stdio().await;
                match shutdown::TerminatedProcesses::signal_descendants() {
                    Ok(processes) => terminated_processes = Some(processes),
                    Err(error) => eprintln!("noa-code: cannot stop descendant processes: {error}"),
                }
                ExitCode::from(143)
            }
            status = &mut work => status,
        }
    } else {
        work.await
    };
    if terminated {
        plugin_install.finish(true).await;
        if let Some((_, settings, _)) = &session_end {
            settings.stop_file_watches();
        }
        if let Some(stream) = &mut stream {
            stream.cancel_pending_work();
        }
    }
    background.exit_and_wait().await;
    if let Some(processes) = terminated_processes
        && let Err(error) = processes.wait().await
    {
        eprintln!("noa-code: cannot wait for stopped processes: {error}");
    }
    for turn in interrupted_turns {
        if let Err(error) = turn.record() {
            eprintln!("noa-code: cannot record termination: {error}");
        }
    }
    let mut restart_from = None;
    if let Some((cwd, settings, mut reason)) = session_end {
        if terminated {
            reason = EndReason::Other;
            let sdk = async {
                if let Some(stream) = &mut stream
                    && let Err(error) = stream
                        .run_exit_hook(
                            settings.start_input(&cwd),
                            reason,
                            settings.session_end_budget(reason),
                            &mut io::stdout(),
                        )
                        .await
                {
                    eprintln!("noa-code: cannot complete the SDK SessionEnd hook: {error}");
                }
            };
            tokio::join!(settings.end_session(&cwd, reason), sdk);
        } else {
            settings
                .take_post_model_switch(model_switch_hooks::POST_WAIT)
                .await;
            settings.end_session(&cwd, reason).await;
            let saved = settings.transcript().filter(|path| path.is_file());
            if interactive_worktree && let Some(path) = saved {
                if restart::requested() {
                    restart_from = Some(path);
                } else if let Some(hint) = sessions::resume_hint(
                    std::env::var(sessions::RESUME_HINT_COMMAND).ok().as_deref(),
                    &path,
                ) {
                    eprintln!("\n{hint}");
                }
            }
        }
    }
    if !terminated {
        background.close_team();
    }
    if interactive_worktree
        && status == ExitCode::SUCCESS
        && let Some(worktree) = custom_worktree
        && let Err(error) = worktree.finish().await
    {
        eprintln!("noa-code: cannot remove hook-created worktree: {error}");
    }
    let stdio = noa_code_tools::mcp::shutdown_stdio().await;
    if let Some(telemetry) = active_telemetry.take() {
        telemetry.shutdown().await;
    }
    if let Some(path) = restart_from {
        drop(stdio);
        return fail(&format!("cannot restart: {}", restart::exec(&path)));
    }
    let Some(destination) = foreground_destination else {
        return status;
    };
    drop(stdio);
    let result = match destination {
        ForegroundDestination::Agents(id) => tui::agent_view::run(
            None,
            tui::agent_view::Dispatch::default(),
            mode,
            tui::agent_view::Start::Foreground(&id),
        ),
        ForegroundDestination::Attach(attachment) => attachment
            .open(verbose, |cwd| {
                let policy =
                    settings::managed::PluginPolicy::read(Path::new(settings::managed::DIRECTORY))
                        .map_err(|error| error.to_string())?;
                settings::Settings::load_for_launch(
                    cwd,
                    claude_config_dir().as_deref(),
                    InstructionSources::ALL,
                    None,
                    policy,
                    mode,
                )
            })
            .and_then(|outcome| finish_attachment(outcome, verbose, mode)),
    };
    result.map_or_else(|error| fail(&error.to_string()), |()| status)
}
