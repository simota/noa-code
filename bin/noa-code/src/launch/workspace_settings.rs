use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;

use noa_code_agent::InstructionSources;

use super::arguments::{LaunchArguments, LaunchOptions};
use super::options::LaunchCli;
use super::session_opening::{SessionIdentity, SessionOpening, SessionOutput};
use super::session_target::SessionTarget;
use crate::run_exit::{fail, fail_startup};
use crate::workspace_trust::{WorkspaceApproval, approve_workspace, saved_workspace_trust};
use crate::{mcp, plugins, print_output, settings, tui, updates, worktree};

pub(super) struct WorkspaceSettings {
    pub(super) mode: settings::LaunchMode,
    pub(super) workspace_approved: bool,
    pub(super) settings: settings::Settings,
    pub(super) marketplace_removals: Vec<String>,
    pub(super) stream_json_startup: bool,
    pub(super) emit_startup_failures: bool,
    pub(super) max_turns: usize,
    pub(super) advisor_enabled: bool,
    pub(super) global_agents_config: Option<PathBuf>,
}

pub(super) struct WorkspaceContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) arguments: &'a mut LaunchArguments,
    pub(super) cli: &'a mut LaunchCli,
    pub(super) target: &'a SessionTarget,
    pub(super) identity: &'a SessionIdentity,
    pub(super) output: &'a mut SessionOutput,
    pub(super) opening: &'a SessionOpening,
    pub(super) custom_worktree: &'a Option<worktree::hooks::Launch>,
    pub(super) managed_plugins: settings::managed::PluginPolicy,
}

pub(super) async fn load_workspace_settings(
    context: WorkspaceContext<'_>,
) -> Result<WorkspaceSettings, ExitCode> {
    let WorkspaceContext {
        options,
        arguments,
        cli,
        target,
        identity,
        output,
        opening,
        custom_worktree,
        managed_plugins,
    } = context;
    let LaunchOptions {
        mode,
        ask_workspace_trust,
        safe_mode,
        instruction_sources,
        ref claude_config,
        rich,
        bare,
        restricted,
        move_session,
        ref explicit_settings,
        claude_mode,
        permissions,
        ref allowed_tools,
        explorer,
        trust_project_instructions,
        interactive,
        print,
        format,
        max_turns,
        ref reader,
        no_arguments,
        interactive_terminal,
        ..
    } = *options;
    let requested_worktree = &target.requested_worktree;
    let print_id = &identity.print_id;
    let structured_output = &mut output.structured_output;
    let cwd = &opening.cwd;
    let saved_config = opening.original_config.as_ref();
    let mode = if ask_workspace_trust {
        let workspace_permissions_approved =
            if cli.approved_workspace.as_deref() == Some(cwd.as_path()) {
                true
            } else {
                let inherited = requested_worktree.as_deref() == Some(cwd.as_path())
                    && custom_worktree.is_none();
                let sources = if safe_mode {
                    InstructionSources::default()
                } else {
                    instruction_sources
                };
                match approve_workspace(cwd, claude_config.as_deref(), sources, inherited, rich) {
                    Ok(WorkspaceApproval::Trusted { grants }) => grants,
                    Ok(WorkspaceApproval::Declined) => return Err(fail("Workspace not trusted.")),
                    Ok(WorkspaceApproval::Cancelled) => return Err(ExitCode::SUCCESS),
                    Err(error) => {
                        return Err(fail(&format!("cannot confirm workspace trust: {error}")));
                    }
                }
            };
        settings::LaunchMode {
            workspace_approved: true,
            workspace_permissions_approved,
            ..mode
        }
    } else {
        mode
    };
    let workspace_approved = mode.workspace_approved && !bare && !safe_mode && !restricted;
    if move_session {
        let original = &saved_config.expect("moving an existing session").cwd;
        let mut source = match settings::Settings::load_for_launch(
            original,
            claude_config.as_deref(),
            instruction_sources,
            explicit_settings.clone(),
            managed_plugins.clone(),
            settings::LaunchMode {
                workspace_approved: false,
                workspace_permissions_approved: false,
                ..mode
            },
        ) {
            Ok(settings) => settings,
            Err(error) => return Err(fail(&error)),
        };
        if let Err(error) = source.configure_permissions(
            original,
            claude_mode,
            permissions,
            saved_config.map(|config| config.permissions.as_str()),
            allowed_tools,
        ) {
            return Err(fail(&error));
        }
        if let Err(error) = source.permissions.change_directory_target(original, cwd) {
            return Err(fail(&format!("cannot change working directory: {error}")));
        }
        let verified = custom_worktree.as_ref().map_or_else(
            || worktree::verify_location(original),
            |custom| Ok(Some(custom.root().to_owned())),
        );
        match verified {
            Ok(Some(root)) if !cwd.starts_with(&root) => {
                return Err(fail("directory is outside the isolated worktree"));
            }
            Err(error) => return Err(fail(&format!("cannot verify worktree isolation: {error}"))),
            _ => {}
        }
    }
    let mut settings = match settings::Settings::load_for_launch(
        cwd,
        claude_config.as_deref(),
        instruction_sources,
        explicit_settings.clone(),
        managed_plugins,
        mode,
    ) {
        Ok(settings) => settings,
        Err(error) => return Err(fail(&error)),
    };
    let mut marketplace_removals = Vec::new();
    if !explorer && !bare && !safe_mode {
        let reconciled = Box::pin(
            plugins::Store::new(
                cwd,
                claude_config.as_deref(),
                instruction_sources,
                &settings.permissions,
            )
            .with_managed(&settings.managed_plugins)
            .reconcile_startup_marketplaces(
                &settings,
                trust_project_instructions || workspace_approved,
            ),
        )
        .await;
        reconciled.print();
        marketplace_removals = reconciled.removed;
        if reconciled.changed {
            settings = match settings::Settings::load_for_launch(
                cwd,
                claude_config.as_deref(),
                instruction_sources,
                explicit_settings.clone(),
                settings.managed_plugins,
                mode,
            ) {
                Ok(settings) => settings,
                Err(error) => return Err(fail(&error)),
            };
        }
    }
    settings.carried_extra_body = cli.carried_extra_body.take();
    settings.trusted_workspace_gateway = !interactive
        || trust_project_instructions
        || workspace_approved
        || saved_workspace_trust(cwd, claude_config.as_deref());
    settings.flag_betas = std::mem::take(&mut arguments.flag_betas);
    settings.flag_advisor_model = arguments.advisor.take();
    let stream_json_startup = print && format == print_output::Format::StreamJson;
    let emit_startup_failures = stream_json_startup
        && (settings.startup_failure_results()
            || std::env::var_os("CLAUDE_CODE_STARTUP_FAILURE_RESULTS")
                .is_some_and(|value| value == "1"));
    if let Err(error) = settings
        .version_policy()
        .check_startup(&updates::SemVer::current())
    {
        return Err(fail_startup(
            emit_startup_failures,
            error.startup_failure_reason(),
            &error.to_string(),
            print_id.as_deref(),
        ));
    }
    if let Some(output) = structured_output.as_mut() {
        *output = std::mem::replace(
            output,
            print_output::Output::new(io::stdout(), format, false, false, String::new()),
        )
        .with_session_state_events(settings.emit_session_state_events());
    }
    let max_turns = match max_turns {
        Some(turns) => turns,
        None => match settings.max_turns() {
            Ok(Some(turns)) => turns,
            Ok(None) => 100,
            Err(error) => return Err(fail(&error)),
        },
    };
    let advisor_enabled = !settings.advisor_disabled();
    if let Err(error) = settings.advisor_model() {
        if cli.background_input.is_none() {
            return Err(fail(&error));
        }
        settings.set_session_advisor(None);
    }
    settings.flag_fast_mode = cli.agent_view_fast_mode.or(settings.flag_fast_mode);
    if matches!(reader, tui::screen_reader::Preference::Unset)
        && settings.project_screen_reader_requested
    {
        eprintln!("Screen reader mode is off: project settings can't turn it on.");
    }
    let global_agents_config = settings
        .agent_view_enabled()
        .then(|| mcp::global_config(claude_config.as_deref()))
        .flatten();
    if no_arguments
        && interactive_terminal
        && !tui::screen_reader::enabled()
        && io::stderr().is_terminal()
        && let Some(path) = global_agents_config.as_deref()
    {
        match settings::default_to_agents_view(path) {
            Ok(true) => {
                return Err(tui::agent_view::run_from_startup(settings::LaunchMode {
                    workspace_approved: false,
                    workspace_permissions_approved: false,
                    ..mode
                })
                .map_or_else(|error| fail(&error.to_string()), |()| ExitCode::SUCCESS));
            }
            Ok(false) => {}
            Err(error) => eprintln!("Cannot read the default Agent View preference: {error}"),
        }
    }
    Ok(WorkspaceSettings {
        mode,
        workspace_approved,
        settings,
        marketplace_removals,
        stream_json_startup,
        emit_startup_failures,
        max_turns,
        advisor_enabled,
        global_agents_config,
    })
}
