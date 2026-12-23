use std::process::ExitCode;

use super::arguments::{LaunchArguments, LaunchOptions};
use super::options::LaunchCli;
use super::session_opening::{SessionIdentity, SessionOpening};
use crate::launch_model::startup_model;
use crate::providers::Backend;
use crate::run_exit::fail;
use crate::session_start::SessionStart;
use crate::{print_output, settings};

pub(super) struct StartupModel {
    pub(super) anthropic_model: bool,
    pub(super) sdk_agent_model_pinned: bool,
    pub(super) report_restored_model: bool,
    pub(super) access_request: Option<String>,
    pub(super) model: Option<String>,
    pub(super) command_model: Option<String>,
}

pub(super) struct ModelContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) arguments: &'a mut LaunchArguments,
    pub(super) cli: &'a LaunchCli,
    pub(super) identity: &'a SessionIdentity,
    pub(super) opening: &'a SessionOpening,
    pub(super) start: &'a SessionStart<'a>,
    pub(super) settings: &'a settings::Settings,
    pub(super) active_agent: &'a Option<noa_code_tools::AgentDefinition>,
    pub(super) structured_output: &'a mut Option<print_output::Output>,
}

pub(super) fn choose_startup_model(context: ModelContext<'_>) -> Result<StartupModel, ExitCode> {
    let ModelContext {
        options,
        arguments,
        cli,
        identity,
        opening,
        start,
        settings,
        active_agent,
        structured_output,
    } = context;
    let LaunchOptions {
        provider,
        move_session,
        explorer,
        handoff,
        ..
    } = *options;
    let SessionIdentity {
        foreground_copy,
        foreground_handoff,
        ..
    } = *identity;
    let saved_config = opening.original_config.as_ref();
    let model = arguments.model.take();
    let anthropic_model = provider.map_or_else(
        || saved_config.is_none_or(|config| config.provider == "anthropic"),
        |provider| provider == Backend::Anthropic,
    );
    let sdk_agent_model_pinned = !anthropic_model
        || model.is_some()
        || settings.model_environment("ANTHROPIC_MODEL").is_some();
    let agent_model = active_agent
        .as_ref()
        .and_then(|agent| agent.model.as_deref())
        .filter(|model| anthropic_model && *model != "inherit");
    let report_restored_model = !sdk_agent_model_pinned
        && agent_model.is_none()
        && !move_session
        && !foreground_handoff
        && !foreground_copy
        && cli.background_input.is_none();
    let access_request = model.clone().or_else(|| agent_model.map(str::to_owned));
    let model = if options.auto_route
        && saved_config.is_none()
        && !sdk_agent_model_pinned
        && agent_model.is_none()
        && settings.model_from_personal_settings()
    {
        None
    } else {
        startup_model(
            settings,
            (model, agent_model),
            saved_config,
            (
                anthropic_model && !explorer,
                handoff
                    || move_session
                    || foreground_handoff
                    || foreground_copy
                    || cli.background_input.is_some()
                        && !cli.fork_session
                        && start.has_paused_turn(),
            ),
            structured_output.as_mut(),
        )
        .map_err(|error| fail(&error))?
    };
    Ok(StartupModel {
        anthropic_model,
        sdk_agent_model_pinned,
        report_restored_model,
        access_request,
        model,
        command_model: None,
    })
}
