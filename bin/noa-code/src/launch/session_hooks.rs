use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, RwLock};

use noa_code_tools::ClaudePermissionMode;
use serde_json::json;

use super::agent_selection::{AgentCatalog, AgentSelection};
use super::arguments::LaunchOptions;
use super::model_choice::StartupModel;
use super::options::LaunchCli;
use super::permission_setup::PermissionSetup;
use super::session_opening::{SessionIdentity, SessionOpening, SessionOutput};
use super::session_target::SessionTarget;
use crate::model_diagnostics::{LogLevel, ModelDiagnostics};
use crate::providers::Backend;
use crate::run_exit::fail;
use crate::sdk_hooks::EndReason;
use crate::session_start::SessionStart;
use crate::settings::DirectorySettings;
use crate::{
    background_tasks, managed_sessions, peer_messaging, print_output, sdk_hooks, settings,
    team_panes, tool_selection, tui,
};

pub(super) struct SessionHooks {
    pub(super) startup_feedback: sdk_hooks::StartFeedback,
    pub(super) model_diagnostics: Option<ModelDiagnostics>,
    pub(super) session_model_selection: Arc<RwLock<(String, String)>>,
}

pub(super) struct HookContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) cli: &'a mut LaunchCli,
    pub(super) target: &'a SessionTarget,
    pub(super) identity: &'a SessionIdentity,
    pub(super) session_output: &'a SessionOutput,
    pub(super) opening: &'a SessionOpening,
    pub(super) start: &'a SessionStart<'a>,
    pub(super) settings: &'a settings::Settings,
    pub(super) tool_selection: &'a tool_selection::Selection,
    pub(super) catalog: &'a AgentCatalog,
    pub(super) agents: &'a AgentSelection,
    pub(super) access: &'a PermissionSetup,
    pub(super) startup_model: &'a StartupModel,
    pub(super) peers: &'a Option<Arc<peer_messaging::Session>>,
    pub(super) background: &'a background_tasks::Tasks,
    pub(super) session_end: &'a mut Option<(PathBuf, DirectorySettings, EndReason)>,
}

pub(super) async fn start_session_hooks(
    context: HookContext<'_>,
) -> Result<SessionHooks, ExitCode> {
    let HookContext {
        options,
        cli,
        target,
        identity,
        session_output,
        opening,
        start,
        settings,
        tool_selection,
        catalog,
        agents,
        access,
        startup_model,
        peers,
        background,
        session_end,
    } = context;
    let LaunchOptions {
        format,
        explorer,
        bare,
        ref claude_config,
        interactive_terminal,
        streamed_input,
        interactive,
        print,
        setup_trigger,
        slash_commands,
        provider,
        auto_route,
        ..
    } = *options;
    let SessionTarget {
        ref worktree_session_id,
        ref name,
        ..
    } = *target;
    let SessionIdentity {
        ref print_id,
        ref session_path,
        ..
    } = *identity;
    let SessionOutput {
        save_next,
        ref first_session_id,
        ..
    } = *session_output;
    let SessionOpening {
        ref cwd,
        launch_source,
        ..
    } = *opening;
    let saved_config = opening.original_config.as_ref();
    let AgentCatalog {
        ref agent_catalog,
        ref active_agent,
        ..
    } = *catalog;
    let AgentSelection {
        ref session_agent,
        ref task,
        ..
    } = *agents;
    let permissions_label = access.permissions_label;
    let StartupModel {
        anthropic_model,
        ref model,
        ref command_model,
        ..
    } = *startup_model;
    let directories = &settings.directories;
    directories.configure_command_hooks(
        background.clone(),
        format == print_output::Format::StreamJson,
        cli.include_hook_events,
        cli.init_only,
    );
    let session_model_selection = Arc::new(std::sync::RwLock::new((
        command_model
            .as_deref()
            .or(model.as_deref())
            .or(saved_config.map(|config| config.model.as_str()))
            .unwrap_or_default()
            .to_owned(),
        String::new(),
    )));
    if !explorer && !bare {
        let hook_backend = if anthropic_model {
            Backend::Anthropic
        } else {
            Backend::Openai
        };
        settings.configure_model_hooks(
            hook_backend,
            None,
            background.spend().clone(),
            (cwd, tool_selection),
            session_model_selection.clone(),
        );
    }
    if let Some(agent) = &active_agent
        && !agent.hooks.is_empty()
        && agent_catalog.permits_hooks(agent)
    {
        directories.replace_agent_hooks(cwd, agent.hooks.clone());
    }
    let team_root = claude_config.as_ref().filter(|_| {
        (interactive_terminal && !streamed_input || cli.background_team.is_some())
            && !explorer
            && !cli.no_session_persistence
            && settings.agent_teams_enabled()
    });
    if cli.background_team.is_some() && team_root.is_none() {
        return Err(fail(
            "The carried agent team requires its original team configuration.",
        ));
    }
    let teammate_mode = match cli.teammate_mode {
        Some(mode) => mode,
        None if team_root.is_some() => match settings.teammate_mode() {
            Ok(mode) => mode,
            Err(error) => return Err(fail(&error)),
        },
        None => team_panes::Mode::InProcess,
    };
    let hook_path = session_path.as_deref().or(match &start {
        SessionStart::InPlace(saved) => Some(saved.path()),
        _ => None,
    });
    let hook_id = print_id
        .as_deref()
        .or(first_session_id.as_deref())
        .or(worktree_session_id.as_deref());
    let team_id = if team_root.is_some() && hook_id.is_none() {
        let id = hook_path
            .and_then(managed_sessions::id_from_transcript)
            .map_or_else(managed_sessions::random_session_id, Ok);
        match id {
            Ok(id) => Some(id),
            Err(error) => return Err(fail(&format!("cannot allocate a team session ID: {error}"))),
        }
    } else {
        None
    };
    if (interactive || streamed_input || directories.has_lifecycle_hooks())
        && let Err(error) =
            directories.start_session(hook_path, hook_id.or(team_id.as_deref()), save_next, print)
    {
        return Err(fail(&format!("cannot prepare session hooks: {error}")));
    }
    let debug = cli.debug.as_deref().or_else(|| {
        std::env::var("DEBUG")
            .ok()
            .as_deref()
            .is_some_and(settings::enabled_switch)
            .then_some("")
    });
    let debug_file = cli.debug_file.take().or_else(|| {
        debug?;
        std::env::var_os("CLAUDE_CODE_DEBUG_LOGS_DIR")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    });
    let model_diagnostics = ModelDiagnostics::for_run(
        (
            (print && cli.background_input.is_none()).then_some(format),
            interactive && !print && cli.background_input.is_none(),
        ),
        debug,
        debug_file,
        claude_config.as_deref(),
        cli.background_id
            .as_deref()
            .or(hook_id)
            .or(directories.current_session_id().as_deref())
            .or(hook_path
                .and_then(managed_sessions::id_from_transcript)
                .as_deref()),
    )
    .map(ModelDiagnostics::with_debug_environment);
    if let Some(diagnostics) = &model_diagnostics {
        diagnostics.log(LogLevel::Debug, "startup", || "Session configured".into());
        directories.mods().attach_diagnostics(diagnostics);
    }
    if let Some(error) = peers
        .as_deref()
        .and_then(peer_messaging::Session::socket_error)
    {
        let reason = tui::safe_text(&error.to_string()).replace(['\n', '\t'], " ");
        let notice = format!("Peer inbox socket unavailable ({reason})");
        eprintln!("noa-code: {notice}");
        if let Some(diagnostics) = &model_diagnostics {
            diagnostics.log(LogLevel::Warn, "peer-messaging", || notice);
        }
    }
    if let Some(root) = team_root
        && let Err(error) = background.configure_team(root.clone(), || {
            cli.background_team.as_ref().map_or_else(
                || directories.ensure_hook_session(),
                |team| Ok(team.session.clone()),
            )
        })
    {
        return Err(fail(&format!("cannot prepare the agent team: {error}")));
    }
    if let Some(team) = cli.background_team.take() {
        background.receive_team(team);
    }
    background.set_teammate_mode(teammate_mode, cwd.clone());
    if let Some(saved) = start.continuing_snapshot() {
        background
            .checklist()
            .restore_expanded(saved.context.task_list_expanded);
    }
    if print
        || directories.has_end_hooks()
        || directories.has_turn_hooks(sdk_hooks::INSTRUCTIONS_LOADED)
        || interactive && slash_commands
    {
        *session_end = Some((cwd.clone(), directories.clone(), EndReason::Other));
    }
    if let Some(trigger) = setup_trigger {
        Box::pin(sdk_hooks::setup(directories, cwd, trigger)).await;
    }
    let print_clear_command = (print && !streamed_input && slash_commands)
        .then(|| {
            task.as_ref()
                .and_then(|task| tui::clear_invocation(&task.text))
        })
        .flatten();
    let startup_feedback = if !streamed_input
        && print_clear_command.is_none()
        && directories.needs_session_start(launch_source)
    {
        let mut input = directories.start_input(cwd);
        input["permission_mode"] = serde_json::json!(
            permissions_label
                .parse::<ClaudePermissionMode>()
                .unwrap_or(ClaudePermissionMode::Manual)
                .name()
        );
        let title = name.as_deref().or_else(|| {
            start
                .continuing_snapshot()
                .and_then(|saved| saved.name.as_deref())
        });
        if let Some(title) = title {
            input["session_title"] = serde_json::json!(title);
        }
        if let Some(agent) = &session_agent {
            input["agent_type"] = serde_json::json!(agent.name);
        }
        let backend = provider.unwrap_or_else(|| match saved_config {
            Some(config) if config.provider == "openai" => Backend::Openai,
            _ => Backend::Anthropic,
        });
        let chosen = command_model
            .as_deref()
            .or(model.as_deref())
            .or_else(|| saved_config.map(|config| config.model.as_str()));
        if (chosen.is_some() || !auto_route)
            && let Ok(model) = backend.model(chosen.map(str::to_owned))
        {
            input["model"] = json!(settings.request_model(backend, &model, false));
        }
        sdk_hooks::start_session(directories, cwd, input, launch_source, None, None).await
    } else {
        sdk_hooks::StartFeedback::default()
    };
    if cli.init_only {
        return Err(ExitCode::SUCCESS);
    }
    Ok(SessionHooks {
        session_model_selection,
        model_diagnostics,
        startup_feedback,
    })
}
