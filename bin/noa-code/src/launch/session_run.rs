use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Mutex;

use noa_code_tools::ProtectedPaths;

use super::agent_selection::{AgentCatalog, AgentSelection};
use super::arguments::{LaunchArguments, LaunchOptions};
use super::early_exits::TaskStart;
use super::file_state::FileState;
use super::mcp_startup::McpSetup;
use super::model_choice::StartupModel;
use super::options::LaunchCli;
use super::peer_session::PeerSetup;
use super::permission_setup::PermissionSetup;
use super::plugin_setup::PluginSetup;
use super::session_hooks::SessionHooks;
use super::session_opening::{SessionIdentity, SessionOpening, SessionOutput};
use super::session_prompt::SessionPrompt;
use super::session_scope::SessionScope;
use super::workspace_settings::WorkspaceSettings;
use super::{
    base_tools, conversation, model_setup, sdk_startup, session_commands, session_controls,
};
use crate::plugin_reload::{PluginInstall, PluginReload};
use crate::prompt_turn::ForegroundDestination;
use crate::sdk_hooks::EndReason;
use crate::session_start::SessionStart;
use crate::settings::DirectorySettings;
use crate::usage_view::Pricing;
use crate::{
    background_tasks, lsp, managed_sessions, plugins, print_input, shutdown, telemetry,
    tool_selection, tui, worktree,
};

pub(super) struct SessionContext<'a, 's> {
    pub(super) options: &'a LaunchOptions,
    pub(super) identity: &'a SessionIdentity,
    pub(super) name: &'a mut Option<String>,
    pub(super) workspace: &'a mut WorkspaceSettings,
    pub(super) opening: &'a mut SessionOpening,
    pub(super) access: &'a PermissionSetup,
    pub(super) protected: &'a ProtectedPaths,
    pub(super) files: &'a mut FileState,
    pub(super) catalog: &'a AgentCatalog,
    pub(super) peer_setup: &'a mut PeerSetup,
    pub(super) mcp: &'a McpSetup,
    pub(super) plugin_dirs: &'a [PathBuf],
    pub(super) cli: LaunchCli,
    pub(super) pricing: Pricing,
    pub(super) tool_selection: tool_selection::Selection,
    pub(super) arguments: LaunchArguments,
    pub(super) store: Option<managed_sessions::Store>,
    pub(super) status_worktree: Option<tui::StatusWorktree>,
    pub(super) resume_options: Vec<OsString>,
    pub(super) initial_draft: Option<String>,
    pub(super) session_output: SessionOutput,
    pub(super) start: SessionStart<'s>,
    pub(super) scope: SessionScope,
    pub(super) plugin_setup: PluginSetup,
    pub(super) agents: AgentSelection,
    pub(super) startup_model: StartupModel,
    pub(super) hooks: SessionHooks,
    pub(super) task_start: TaskStart,
    pub(super) mcp_startup: tokio::task::JoinSet<()>,
    pub(super) session_prompt: SessionPrompt,
    pub(super) background: &'a background_tasks::Tasks,
    pub(super) session_end: &'a mut Option<(PathBuf, DirectorySettings, EndReason)>,
    pub(super) stream: &'a mut Option<print_input::Stream>,
    pub(super) recording: &'a shutdown::Recording,
    pub(super) plugin_install: &'a PluginInstall,
    pub(super) custom_worktree: &'a mut Option<worktree::hooks::Launch>,
    pub(super) foreground_destination: &'a mut Option<ForegroundDestination>,
    pub(super) plugin_archives: &'a [plugins::archives::Archive],
    pub(super) active_telemetry: &'a mut Option<telemetry::Telemetry>,
}

pub(super) async fn run_session(context: SessionContext<'_, '_>) -> Result<ExitCode, ExitCode> {
    let SessionContext {
        options,
        identity,
        name,
        workspace,
        opening,
        access,
        protected,
        files,
        catalog,
        peer_setup,
        mcp,
        plugin_dirs,
        mut cli,
        pricing,
        tool_selection,
        mut arguments,
        store,
        status_worktree,
        resume_options,
        mut initial_draft,
        mut session_output,
        mut start,
        scope,
        mut plugin_setup,
        mut agents,
        mut startup_model,
        mut hooks,
        task_start,
        mcp_startup,
        session_prompt,
        background,
        session_end,
        stream,
        recording,
        plugin_install,
        custom_worktree,
        foreground_destination,
        plugin_archives,
        active_telemetry,
    } = context;
    let settings = &workspace.settings;
    let cwd = &opening.cwd;
    let saved_config = opening.original_config.as_ref();
    let (mut handles, controls) = Box::pin(session_controls::prepare_controls(
        session_controls::ControlsContext {
            options,
            cwd,
            settings,
            cli: &mut cli,
            print_id: &identity.print_id,
            start: &start,
            plugins: &plugin_setup.plugins,
            profile: &files.profile,
            protected,
            access,
            bypass_available: peer_setup.bypass_available,
            tool_selection: &tool_selection,
            added_directories: &scope.added_directories,
            structured_output: &mut session_output.structured_output,
            background,
        },
    ))
    .await?;
    let plugin_reload = PluginReload {
        cwd,
        managed_plugins: &settings.managed_plugins,
        marketplace_removals: &workspace.marketplace_removals,
        install: plugin_install,
        background,
        roots: plugin_dirs,
        archives: plugin_archives,
        config: options.claude_config.as_deref(),
        sources: options.instruction_sources,
        explicit: options
            .explicit_settings
            .as_ref()
            .map(|(argument, _)| argument.as_os_str()),
        sdk_flag_settings: options
            .explicit_settings
            .as_ref()
            .map(|(_, settings)| settings),
        directories: &settings.directories,
        rules: &settings.permissions,
        permissions: access.permissions,
        protected,
        files: &controls.context_files,
        agents: &catalog.agent_catalog,
        styles: &controls.styles,
        themes: controls.themes.as_deref(),
        monitors: handles.monitors.take(),
        language_servers: &controls.language_servers,
        lsp_tool_enabled: !options.explorer && tool_selection.permits(lsp::NAME),
        skills_enabled: controls.load_skills,
        skill_listing_enabled: controls.load_skills
            && (tool_selection.permits("Skill") || tool_selection.permits("project_context")),
        slash_commands: options.slash_commands,
        advisor_enabled: workspace.advisor_enabled,
        doctor_enabled: settings.doctor_enabled(),
        doctor_prompt_audit_enabled: settings.doctor_prompt_audit_enabled(),
        mode: workspace.mode,
        interactive: options.interactive && !options.print,
        trust_workspace: options.trust_project_instructions,
        mcp: (options.interactive_terminal && !options.print && !options.strict_mcp_config)
            .then_some(&mcp.mcp_connections),
        background_mcp: (!options.explorer && !options.strict_mcp_config)
            .then_some(&mcp.mcp_connections),
        applied_enablement: Mutex::new(std::mem::take(&mut plugin_setup.plugin_enablement)),
        sdk_sources: Mutex::default(),
        sdk_inventory: Mutex::new((
            std::mem::take(&mut plugin_setup.sdk_plugins),
            plugin_setup.plugin_error_count,
        )),
    };
    if !options.explorer {
        let saved = start.continuing_snapshot();
        Box::pin(plugin_reload.activate_pending(
            saved.and_then(|snapshot| snapshot.stop.as_ref()),
            saved.is_some_and(|snapshot| !snapshot.messages.is_empty()),
        ))
        .await;
    }
    if std::mem::take(&mut hooks.startup_feedback.reload_skills) {
        controls.context_files.reload_skills();
    }
    let tools = Box::pin(base_tools::prepare_base_tools(
        base_tools::BaseToolContext {
            options,
            cli: &mut cli,
            start: &start,
            launch_source: opening.launch_source,
            saved_config,
            settings,
            permissions: access.permissions,
            protected,
            launch_directories: &scope.launch_directories,
            mcp_dialog: mcp.mcp_dialog,
            notification_channel: mcp.notification_channel,
            mcp_connections: &mcp.mcp_connections,
            language_servers: &controls.language_servers,
            load_skills: controls.load_skills,
            plan_file: handles.plan_file.take(),
            plan_tool_context: controls.plan_tool_context,
            permission_controls: &handles.permission_controls,
            bypass_available: peer_setup.bypass_available,
            mcp_permission_prompt: &arguments.mcp_permission_prompt,
            monitors: &plugin_reload.monitors,
            context_files: &controls.context_files,
            tool_selection: &tool_selection,
            background,
        },
    ))
    .await;
    let tool_specs = base_tools::ToolSpecs {
        explorer: options.explorer,
        anthropic_start: tools.anthropic_start,
        settings,
        tool_selection: &tool_selection,
        sdk_main_agent: &tools.sdk_main_agent,
        session_agent: &agents.session_agent,
        base_tools: &tools.base_tools,
        ide_session: &mcp.ide_session,
        brief_tool: &tools.brief_tool,
        background,
        mcp_connections: &mcp.mcp_connections,
    };
    let mut models = Box::pin(model_setup::prepare_models(
        model_setup::ModelSetupContext {
            options,
            settings,
            active_agent: &catalog.active_agent,
            permission_notifications: &mcp.permission_notifications,
            ide_session: &mcp.ide_session,
            styles: &controls.styles,
            themes: &controls.themes,
            arguments: &mut arguments,
            cli: &mut cli,
            start: &start,
            saved_config,
            launch_source: opening.launch_source,
            global_agents_config: workspace.global_agents_config.take(),
            checkpoints: &files.checkpoints,
            model_diagnostics: hooks.model_diagnostics.take(),
            model: &startup_model.model,
            command_model: &startup_model.command_model,
            report_restored_model: startup_model.report_restored_model,
            launch_planning: access.launch_planning,
            anthropic_start: tools.anthropic_start,
            switch_hooks: &handles.switch_hooks,
            context_files: &controls.context_files,
            structured_output: &mut session_output.structured_output,
        },
    ))
    .await;
    let mut startup_state = model_setup::prepare_startup_state(model_setup::StartupStateContext {
        options,
        cli: &mut cli,
        start: &start,
        settings,
        startup_mcp_tasks: &tools.startup_mcp_tasks,
        carried_mcp_tasks: &tools.carried_mcp_tasks,
        missed_wakeup: scope.missed_wakeup,
        automatic_resume: &task_start.automatic_resume,
        resume_paused_turn: task_start.resume_paused_turn,
        structured_output: &mut session_output.structured_output,
        background,
    });
    let sdk_init = sdk_startup::SdkInit {
        cwd,
        settings,
        mcp_connections: &mcp.mcp_connections,
        styles: &controls.styles,
        context_files: &controls.context_files,
        plugin_reload: &plugin_reload,
        slash_commands: options.slash_commands,
        advisor_enabled: workspace.advisor_enabled,
    };
    let early_start_hook = ((cli.background_input.is_some() || startup_state.starts_without_input)
        && !(options.auto_route && saved_config.is_none() && startup_model.model.is_none()))
    .then_some((
        opening.launch_source,
        models.command_start || startup_state.starts_without_input,
    ));
    let wake_for_peers =
        !options.auto_route || saved_config.is_some() || startup_model.model.is_some();
    let config_changes = settings.watch_config_changes(
        cwd,
        options.claude_config.as_deref(),
        options.instruction_sources,
        controls.load_skills.then_some(&controls.context_files),
    );
    Box::pin(sdk_startup::read_startup_input(
        sdk_startup::StartupInputContext {
            options,
            cli: &cli,
            print_id: &identity.print_id,
            cwd,
            settings,
            saved_config,
            start: &mut start,
            name,
            task: &mut agents.task,
            model: &startup_model.model,
            command_model: &mut startup_model.command_model,
            configured_model: &mut startup_state.configured_model,
            input_event: &mut startup_state.input_event,
            resume_hook_start: &mut models.resume_hook_start,
            sdk_agent_model_pinned: startup_model.sdk_agent_model_pinned,
            sdk_agent_default_prompt: session_prompt.sdk_agent_default_prompt.clone(),
            sdk_main_agent: &tools.sdk_main_agent,
            system: &session_prompt.system,
            agent_catalog: &catalog.agent_catalog,
            advisor_enabled: workspace.advisor_enabled,
            plugin_dirs,
            plugin_archives,
            styles: &controls.styles,
            mcp_connections: &mcp.mcp_connections,
            context_files: &controls.context_files,
            permission_controls: &handles.permission_controls,
            file_rewind: &files.file_rewind,
            checkpoints: &files.checkpoints,
            launch_directories: &scope.launch_directories,
            model_controls: &models.model_controls,
            plugin_reload: &plugin_reload,
            tool_specs: &tool_specs,
            launch_source: opening.launch_source,
            early_start_hook,
            wake_for_peers,
            command_start: models.command_start,
            automatic_resume: &task_start.automatic_resume,
            resume_paused_turn: task_start.resume_paused_turn,
            startup_schedules: startup_state.startup_schedules,
            startup_background: startup_state.startup_background,
            background,
            stream,
        },
    ))
    .await?;
    let eval_history = opening.eval_history.take();
    let pending_handoff = opening.pending_handoff.take();
    let startup = Box::pin(session_commands::start_session(
        session_commands::CommandsContext {
            options,
            identity,
            name,
            workspace,
            opening,
            files,
            mcp,
            cli: &mut cli,
            pricing: &pricing,
            tool_selection: &tool_selection,
            store: &store,
            status_worktree: &status_worktree,
            resume_options: &resume_options,
            initial_draft: &mut initial_draft,
            session_output: &mut session_output,
            start,
            eval_history,
            scope: &scope,
            plugin_setup: &plugin_setup,
            task: &mut agents.task,
            session_agent: &agents.session_agent,
            startup_model: &mut startup_model,
            hooks: &mut hooks,
            task_start: &task_start,
            session_prompt: &session_prompt,
            controls: &controls,
            permission_controls: &handles.permission_controls,
            switch_hooks: handles.switch_hooks,
            plugin_reload: &plugin_reload,
            tools: &tools,
            tool_specs: &tool_specs,
            models: &mut models,
            state: &mut startup_state,
            sdk_init: &sdk_init,
            early_start_hook,
            wake_for_peers,
            background,
            session_end,
            stream,
            custom_worktree,
            active_telemetry,
        },
    ))
    .await?;
    Box::pin(conversation::run_conversation(
        conversation::ConversationContext {
            options,
            identity,
            name,
            workspace,
            opening,
            access,
            protected,
            catalog,
            mcp,
            controls: &controls,
            plugin_reload: &plugin_reload,
            sdk_init: &sdk_init,
            cli,
            pricing,
            tool_selection,
            arguments,
            store,
            status_worktree,
            resume_options,
            initial_draft,
            session_output,
            pending_handoff,
            scope,
            profile: files.profile.take(),
            diff_workspace: files.diff_workspace.take(),
            checkpoints: files.checkpoints.take(),
            skip_deferred_on_resume: files.skip_deferred_on_resume,
            plugin_setup,
            agents,
            bypass_available: peer_setup.bypass_available,
            attached_peer_reviews: peer_setup._attached_peer_reviews.take(),
            hooks,
            task_start,
            mcp_startup,
            session_prompt,
            permission_controls: handles.permission_controls,
            tools,
            models,
            startup_state,
            config_changes,
            startup,
            background,
            session_end,
            stream,
            recording,
            custom_worktree,
            foreground_destination,
        },
    ))
    .await
}
