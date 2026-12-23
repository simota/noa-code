use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use noa_code_agent::SessionConfig;

use super::arguments::{LaunchArguments, LaunchOptions};
use super::options::LaunchCli;
use crate::launch_model::{local_model, note_startup_model_restore};
use crate::model_diagnostics::ModelDiagnostics;
use crate::session_start::SessionStart;
use crate::tui::permission_notifications::PermissionNotifications;
use crate::{
    background_tasks, config_controls, gateway_models, goal, ide, model_controls,
    model_switch_hooks, output_styles, print_output, sdk_hooks, settings, shell_mode, tui,
};

pub(super) struct ModelSetup<'a> {
    pub(super) resume_hook_start: Option<tokio::sync::oneshot::Sender<()>>,
    pub(super) command_start: bool,
    pub(super) carried_turn_fast: Option<model_controls::FastPreference>,
    pub(super) model_controls: model_controls::Controls<'a>,
    pub(super) config_controls: config_controls::Controls<'a>,
    pub(super) compaction_allowed: bool,
}

pub(super) struct ModelSetupContext<'a, 'b> {
    pub(super) options: &'a LaunchOptions,
    pub(super) settings: &'a settings::Settings,
    pub(super) active_agent: &'a Option<noa_code_tools::AgentDefinition>,
    pub(super) permission_notifications: &'a Option<Arc<PermissionNotifications>>,
    pub(super) ide_session: &'a Option<ide::Session>,
    pub(super) styles: &'a output_styles::Styles<'a>,
    pub(super) themes: &'a Option<Box<tui::theme::Themes<'a>>>,
    pub(super) arguments: &'b mut LaunchArguments,
    pub(super) cli: &'b mut LaunchCli,
    pub(super) start: &'b SessionStart<'b>,
    pub(super) saved_config: Option<&'b SessionConfig>,
    pub(super) launch_source: sdk_hooks::StartSource,
    pub(super) global_agents_config: Option<PathBuf>,
    pub(super) checkpoints: &'b Option<noa_code_tools::checkpoints::FileCheckpoints>,
    pub(super) model_diagnostics: Option<ModelDiagnostics>,
    pub(super) model: &'b Option<String>,
    pub(super) command_model: &'b Option<String>,
    pub(super) report_restored_model: bool,
    pub(super) launch_planning: bool,
    pub(super) anthropic_start: bool,
    pub(super) switch_hooks: &'b model_switch_hooks::ModelSwitchHooks,
    pub(super) context_files: &'b noa_code_tools::ContextFiles,
    pub(super) structured_output: &'b mut Option<print_output::Output>,
}

pub(super) async fn prepare_models<'a>(context: ModelSetupContext<'a, '_>) -> ModelSetup<'a> {
    let ModelSetupContext {
        options,
        settings,
        active_agent,
        permission_notifications,
        ide_session,
        styles,
        themes,
        arguments,
        cli,
        start,
        saved_config,
        launch_source,
        global_agents_config,
        checkpoints,
        model_diagnostics,
        model,
        command_model,
        report_restored_model,
        launch_planning,
        anthropic_start,
        switch_hooks,
        context_files,
        structured_output,
    } = context;
    let LaunchOptions {
        no_compaction,
        ref claude_config,
        instruction_sources,
        interactive,
        print,
        ref requested_effort,
        ref fallback_model,
        max_thinking_tokens,
        explorer,
        provider,
        streamed_input,
        ..
    } = *options;
    let autocompact = arguments.autocompact.take();
    let thinking = arguments.thinking.take();
    let thinking_display = arguments.thinking_display.take();
    let resume_from_model = arguments.resume_from_model.take();
    let directories = &settings.directories;
    let compaction_allowed = !no_compaction && saved_config.is_none_or(|config| config.compaction);
    let config_controls = config_controls::Controls::new(
        settings,
        claude_config.as_deref(),
        instruction_sources.user,
        checkpoints.clone().filter(|_| interactive),
        compaction_allowed,
    )
    .with_verbose_flag(!print && cli.verbose)
    .with_global_agents_config(global_agents_config)
    .with_notifications(permission_notifications.as_deref())
    .with_ide(ide_session.as_ref())
    .with_output_styles(styles)
    .with_themes(themes.as_deref());
    let mut model_controls = model_controls::Controls::new(
        settings,
        requested_effort.as_deref().or_else(|| {
            active_agent
                .as_ref()
                .and_then(|agent| agent.effort.as_deref())
        }),
        fallback_model.as_deref(),
        claude_config.as_deref(),
    )
    .with_auto_compaction(autocompact, compaction_allowed)
    .with_model_diagnostics(model_diagnostics)
    .with_advisor_session_only(cli.background_input.is_some())
    .with_fast_mode(print)
    .with_thinking(thinking, max_thinking_tokens, thinking_display);
    model_controls.switch_hooks = Some(switch_hooks.clone());
    if anthropic_start && !explorer && !settings.replaces_builtin_model_picker() {
        model_controls
            .set_gateway_models(gateway_models::load(settings, claude_config.as_deref()).await);
    }
    let carried_turn_fast = cli.background_fast_mode.take().and_then(|carried| {
        model_controls.restore_fast_mode(carried, std::time::SystemTime::now())
    });
    let command_start = directories.needs_session_start(launch_source);
    let mut resume_hook_start = None;
    if let Ok(selection) = local_model(
        saved_config,
        provider,
        model.as_deref(),
        command_model.as_deref(),
        &model_controls,
    ) {
        switch_hooks.select(selection.backend, &selection.model);
        if report_restored_model
            && directories.has_turn_hooks(model_switch_hooks::POST_MODEL_SWITCH)
            && let Some(saved) = start.continuing_snapshot()
        {
            let after_session_start = if streamed_input && command_start {
                let (ready, wait) = tokio::sync::oneshot::channel();
                resume_hook_start = Some(ready);
                Some(wait)
            } else {
                None
            };
            note_startup_model_restore(
                switch_hooks,
                settings,
                &selection,
                saved,
                (resume_from_model, launch_planning),
                after_session_start,
            );
        }
        if structured_output.is_some() || model_controls.model_diagnostics.is_some() {
            model_controls.warn_active_context_window(selection.backend, &selection.model);
        }
        let window = model_controls.context_window(selection.backend, &selection.model);
        context_files.set_skill_listing_limits(
            settings.skill_listing_max_desc_chars(),
            Some(settings.skill_listing_char_budget(Some(window.1.into()))),
        );
        if let Some(output) = structured_output.as_mut() {
            output.set_model(&settings.request_model(selection.backend, &selection.model, false));
            output.set_fast_mode_status(model_controls.fast_mode_status(selection.backend));
        }
    }
    ModelSetup {
        resume_hook_start,
        command_start,
        carried_turn_fast,
        model_controls,
        config_controls,
        compaction_allowed,
    }
}

pub(super) struct StartupState {
    pub(super) startup_goal: goal::Session,
    pub(super) sdk_turn_init: bool,
    pub(super) starts_without_input: bool,
    pub(super) startup_background: bool,
    pub(super) carried_shells: BTreeMap<String, Vec<shell_mode::process::Received>>,
    pub(super) carried_agents: Vec<background_tasks::agent_handoff::Carried>,
    pub(super) startup_schedules: bool,
    pub(super) input_event: Option<(Option<String>, serde_json::Value)>,
    pub(super) model_menu: model_controls::Environment,
    pub(super) configured_model: Option<crate::providers::SelectedModel>,
}

pub(super) struct StartupStateContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) cli: &'a mut LaunchCli,
    pub(super) start: &'a SessionStart<'a>,
    pub(super) settings: &'a settings::Settings,
    pub(super) startup_mcp_tasks: &'a [crate::mcp::tasks::SavedTask],
    pub(super) carried_mcp_tasks: &'a [crate::mcp::tasks::Carried],
    pub(super) missed_wakeup: bool,
    pub(super) automatic_resume: &'a Option<String>,
    pub(super) resume_paused_turn: bool,
    pub(super) structured_output: &'a mut Option<print_output::Output>,
    pub(super) background: &'a background_tasks::Tasks,
}

pub(super) fn prepare_startup_state(context: StartupStateContext<'_>) -> StartupState {
    let StartupStateContext {
        options,
        cli,
        start,
        settings,
        startup_mcp_tasks,
        carried_mcp_tasks,
        missed_wakeup,
        automatic_resume,
        resume_paused_turn,
        structured_output,
        background,
    } = context;
    let LaunchOptions {
        rich,
        streamed_input,
        slash_commands,
        ..
    } = *options;
    let configured_model = None;
    let model_menu = if rich {
        model_controls::Environment::Rich
    } else {
        model_controls::Environment::Plain
    };
    let input_event = None;
    let startup_schedules = background.schedules().has_jobs();
    let carried_agents = std::mem::take(&mut cli.background_agents);
    let mut carried_shells = BTreeMap::<_, Vec<_>>::new();
    for shell in std::mem::take(&mut cli.background_shells) {
        let owner = shell
            .ancestors
            .last()
            .expect("carried child Bash owner")
            .clone();
        carried_shells.entry(owner).or_default().push(shell);
    }
    let startup_background = !startup_mcp_tasks.is_empty()
        || !carried_mcp_tasks.is_empty()
        || cli.background_input.is_some()
            && (startup_schedules
                || missed_wakeup
                || background.has_running_tasks()
                || background.needs_attention()
                || !carried_agents.is_empty());
    let starts_without_input =
        automatic_resume.is_some() || startup_schedules || startup_background || resume_paused_turn;
    let sdk_turn_init = streamed_input && cli.background_input.is_none();
    let mut startup_goal = goal::Session::default();
    if cli.background_input.is_some()
        && let Some(output) = structured_output.as_mut()
    {
        output.enable_background_events(settings.time_format_preference().0);
        let condition = start
            .continuing_snapshot()
            .filter(|_| slash_commands && settings.allows_session_goal())
            .and_then(|saved| saved.context.goal.as_deref());
        startup_goal.sync_condition(condition);
        output.goal_started_at(startup_goal.started_unix_ms());
    }
    StartupState {
        startup_goal,
        sdk_turn_init,
        starts_without_input,
        startup_background,
        carried_shells,
        carried_agents,
        startup_schedules,
        input_event,
        model_menu,
        configured_model,
    }
}
