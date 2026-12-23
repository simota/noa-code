use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::cli::{Arguments, Command, parse_setting_sources};
use crate::paths::{claude_config_dir, working_directory};
use crate::providers::Backend;
use crate::run_exit::fail;
use crate::session_resume::finish_attachment;
use crate::workspace_trust::{saved_workspace_trust, trust_background_workspace};
use crate::{
    background_sessions, doctor, import_config, plugins, sessions, settings, team_panes, tui,
};

pub(super) struct Invocation<'a> {
    pub(super) command: Option<Command>,
    pub(super) arguments: Arguments,
    pub(super) verbose: bool,
    pub(super) debug: Option<&'a str>,
    pub(super) debug_file: &'a mut Option<PathBuf>,
}

pub(super) async fn dispatch(
    invocation: Invocation<'_>,
    print: bool,
    mode: settings::LaunchMode,
    managed_dir: &Path,
    restricted: bool,
) -> Result<(bool, Arguments), ExitCode> {
    let Invocation {
        command,
        arguments: launch_arguments,
        verbose: cli_verbose,
        debug: cli_debug,
        debug_file: cli_debug_file,
    } = invocation;
    match command {
        None => Ok((!print, launch_arguments)),
        Some(Command::Exec(arguments)) => Ok((false, arguments)),
        Some(Command::Repl(arguments)) => Ok((true, arguments)),
        Some(Command::TeamModelWorker) => unreachable!("model worker handled before setup"),
        Some(Command::WorkspaceMoveRelay) => {
            unreachable!("working directory relay handled before setup")
        }
        Some(Command::BashProcessWorker { .. }) => unreachable!("Bash worker handled before setup"),
        Some(Command::BackgroundWorker { .. }) => {
            unreachable!("background worker handled before setup")
        }
        Some(
            Command::BackgroundSupervisor { .. }
            | Command::BackgroundSupervisorHost { .. }
            | Command::Daemon(_),
        ) => {
            unreachable!("background supervisor handled before setup")
        }
        Some(Command::Agents {
            cwd,
            json,
            all,
            dispatch,
        }) => {
            let result = if !json && io::stdin().is_terminal() && io::stderr().is_terminal() {
                tui::agent_view::run(
                    cwd.as_deref(),
                    dispatch,
                    mode,
                    tui::agent_view::Start::Startup,
                )
            } else {
                background_sessions::list(cwd.as_deref(), json, all)
            };
            Err(result.map_or_else(|error| fail(&error.to_string()), |()| ExitCode::SUCCESS))
        }
        Some(Command::Attach { target, verbose }) => {
            let config = claude_config_dir();
            let verbose = verbose || cli_verbose;
            Err(
                background_sessions::attach(&target, mode, None, None, verbose, |cwd| {
                    let sources = parse_setting_sources(
                        launch_arguments.setting_sources.last().map(String::as_str),
                    )?;
                    let explicit = launch_arguments
                        .settings
                        .last()
                        .map(|value| settings::read_override(value))
                        .transpose()?;
                    let policy = settings::managed::PluginPolicy::read(managed_dir)
                        .map_err(|error| error.to_string())?;
                    settings::Settings::load_for_launch(
                        cwd,
                        config.as_deref(),
                        sources,
                        explicit,
                        policy,
                        mode,
                    )
                })
                .and_then(|outcome| finish_attachment(outcome, verbose, mode))
                .map_or_else(|error| fail(&error.to_string()), |()| ExitCode::SUCCESS),
            )
        }
        Some(Command::Logs { target }) => Err(background_sessions::logs(&target)
            .map_or_else(|error| fail(&error.to_string()), |()| ExitCode::SUCCESS)),
        Some(Command::Stop { target }) => Err(background_sessions::stop(&target)
            .map_or_else(|error| fail(&error.to_string()), |()| ExitCode::SUCCESS)),
        Some(Command::Respawn {
            target,
            all: _,
            trust_project_instructions,
        }) => Err(background_sessions::respawn(target.as_deref(), |cwd| {
            trust_background_workspace(cwd, trust_project_instructions)
        })
        .map_or_else(|error| fail(&error.to_string()), |()| ExitCode::SUCCESS)),
        Some(Command::Rm { target }) => Err(background_sessions::remove(&target).map_or_else(
            |error| fail(&error.to_string()),
            |message| {
                println!("{message}");
                ExitCode::SUCCESS
            },
        )),
        Some(Command::TeamPane {
            directory,
            member_id,
        }) => Err(match team_panes::run_client(&directory, &member_id) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => fail(&error.to_string()),
        }),
        Some(Command::AutoMode { command }) => {
            let arguments = launch_arguments;
            let config = claude_config_dir();
            let personal = config.as_deref().filter(|_| !restricted);
            let backend = arguments.provider.unwrap_or(Backend::Anthropic);
            let result = command
                .run(personal, backend, || {
                    let cwd = working_directory(arguments.cwd.as_deref())
                        .map_err(|error| format!("bad working directory: {error}"))?;
                    let sources = parse_setting_sources(
                        arguments.setting_sources.last().map(String::as_str),
                    )?;
                    let explicit = arguments
                        .settings
                        .last()
                        .map(|value| settings::read_override(value))
                        .transpose()?;
                    settings::Settings::load_with_managed(
                        &cwd,
                        config.as_deref(),
                        mode.setting_sources(sources),
                        explicit,
                        managed_dir,
                    )
                })
                .await;
            Err(match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(&error),
            })
        }
        Some(Command::Auth { command }) => {
            let arguments = launch_arguments;
            let config = claude_config_dir();
            let load_settings = || {
                let cwd = working_directory(arguments.cwd.as_deref())
                    .map_err(|error| format!("bad working directory: {error}"))?;
                let sources =
                    parse_setting_sources(arguments.setting_sources.last().map(String::as_str))?;
                let explicit = arguments
                    .settings
                    .last()
                    .map(|value| settings::read_override(value))
                    .transpose()?;
                let policy = settings::managed::PluginPolicy::read(managed_dir)
                    .map_err(|error| error.to_string())?;
                let mut settings = settings::Settings::load_for_launch(
                    &cwd,
                    config.as_deref(),
                    sources,
                    explicit,
                    policy,
                    mode,
                )?;
                settings.trusted_workspace_gateway = arguments.trust_project_instructions
                    || saved_workspace_trust(&cwd, config.as_deref());
                Ok::<_, String>(settings)
            };
            Err(command
                .run(
                    arguments.provider.unwrap_or(Backend::Anthropic),
                    config.as_deref(),
                    || load_settings().map_err(io::Error::other),
                )
                .unwrap_or_else(|error| fail(&error.to_string())))
        }
        Some(Command::Mcp { command }) => {
            return Err(
                match command.run(mode, managed_dir, cli_debug.is_some()).await {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => fail(&error),
                },
            );
        }
        Some(Command::Import(args)) => {
            let cwd = match working_directory(launch_arguments.cwd.as_deref()) {
                Ok(cwd) => cwd,
                Err(error) => return Err(fail(&error.to_string())),
            };
            return Err(
                match import_config::execute(Ok(args), &cwd, Some(tui::available())).await {
                    Ok(report) => {
                        println!("{report}");
                        ExitCode::SUCCESS
                    }
                    Err(error) => fail(&error),
                },
            );
        }
        Some(Command::Doctor) => {
            let arguments = launch_arguments;
            let cwd = match working_directory(arguments.cwd.as_deref()) {
                Ok(cwd) => cwd,
                Err(error) => return Err(fail(&format!("bad working directory: {error}"))),
            };
            let sources =
                match parse_setting_sources(arguments.setting_sources.last().map(String::as_str)) {
                    Ok(sources) => sources,
                    Err(error) => return Err(fail(&error)),
                };
            let report = doctor::report(
                &cwd,
                claude_config_dir().as_deref(),
                sources,
                arguments.settings.last().map(OsString::as_os_str),
                managed_dir,
            );
            println!("{report}");
            Err(ExitCode::SUCCESS)
        }
        Some(Command::Purge(arguments)) => {
            Err(match arguments.run(launch_arguments.cwd.as_deref()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(&error.to_string()),
            })
        }
        Some(Command::Plugin {
            command: plugins::Command::Validate(validation),
        }) => Err(validation.run(launch_arguments.cwd.as_deref())),
        Some(Command::Plugin {
            command: plugins::Command::Eval(evaluation),
        }) => {
            let cwd = match working_directory(launch_arguments.cwd.as_deref()) {
                Ok(cwd) => cwd,
                Err(error) => return Err(fail(&format!("bad working directory: {error}"))),
            };
            return Err(Box::pin(evaluation.run(
                &cwd,
                managed_dir,
                cli_debug,
                cli_debug_file.take(),
            ))
            .await);
        }
        Some(Command::Plugin {
            command: plugins::Command::Manage(command),
        }) => {
            let arguments = launch_arguments;
            let result = async {
                let cwd = working_directory(arguments.cwd.as_deref())
                    .map_err(|error| format!("bad working directory: {error}"))?;
                let config = claude_config_dir();
                let sources =
                    parse_setting_sources(arguments.setting_sources.last().map(String::as_str))?;
                let explicit = arguments
                    .settings
                    .last()
                    .map(|value| settings::read_override(value))
                    .transpose()?;
                let mut settings = settings::Settings::load_with_managed(
                    &cwd,
                    config.as_deref(),
                    sources,
                    explicit.clone(),
                    managed_dir,
                )?;
                if matches!(&command, plugins::ManagementCommand::List { .. }) {
                    let renames = Box::pin(
                        plugins::Store::new(
                            &cwd,
                            config.as_deref(),
                            sources,
                            &settings.permissions,
                        )
                        .with_managed(&settings.managed_plugins)
                        .migrate_renames(&settings, arguments.trust_project_instructions),
                    )
                    .await;
                    renames.print();
                    if renames.changed {
                        settings = settings::Settings::load_with_policy(
                            &cwd,
                            config.as_deref(),
                            sources,
                            explicit,
                            settings.managed_plugins,
                        )?;
                    }
                }
                let sideloads = Box::pin(arguments.prepare_sideloads(
                    &settings.managed_plugins,
                    plugins::environment_directories(),
                ))
                .await?;
                command
                    .run(
                        &cwd,
                        config.as_deref(),
                        sources,
                        &sideloads.plugins,
                        &settings,
                        arguments.trust_project_instructions,
                    )
                    .await
            }
            .await;
            Err(match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(&error),
            })
        }
        Some(Command::Sessions { directory }) => Err(
            match sessions::list(&directory.unwrap_or_else(|| ".".into())) {
                Ok(list) => {
                    println!("{list}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("noa-code: {error}");
                    ExitCode::FAILURE
                }
            },
        ),
        Some(Command::Export { session, output }) => {
            Err(match sessions::export(&session, output.as_deref()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("noa-code: {error}");
                    ExitCode::FAILURE
                }
            })
        }
    }
}
