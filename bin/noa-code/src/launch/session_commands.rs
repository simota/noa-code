use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use noa_code_noa::TerminalTab;

use super::arguments::LaunchOptions;
use super::base_tools::{BaseTools, ToolSpecs};
use super::early_exits::TaskStart;
use super::file_state::FileState;
use super::mcp_startup::McpSetup;
use super::model_choice::StartupModel;
use super::model_finalize::{self, FinalModel};
use super::model_setup::{ModelSetup, StartupState};
use super::options::LaunchCli;
use super::plugin_setup::PluginSetup;
use super::sdk_startup::{SdkInit, peer_pending};
use super::session_controls::SessionControls;
use super::session_hooks::SessionHooks;
use super::session_opening::{SessionIdentity, SessionOpening, SessionOutput};
use super::session_prompt::SessionPrompt;
use super::session_scope::SessionScope;
use super::workspace_settings::WorkspaceSettings;
use super::{execution_model, print_commands, startup_commands, terminal_setup};
use crate::plugin_reload::PluginReload;
use crate::print_wait::PrintWait;
use crate::providers::{self, Api, Backend};
use crate::run_exit::fail;
use crate::runtime::Terminal;
use crate::sdk_hooks::EndReason;
use crate::session_start::SessionStart;
use crate::settings::DirectorySettings;
use crate::usage_view::Pricing;
use crate::{
    background_tasks, ide, managed_sessions, mcp, model_controls, model_switch_hooks,
    permission_controls, print_input, print_output, sdk_hooks, telemetry, tool_selection, tui,
    usage_view, worktree,
};

pub(super) struct SessionStartup<'a, 's> {
    pub(super) start: SessionStart<'s>,
    pub(super) initial_local_command: bool,
    pub(super) prompt_checks: sdk_hooks::PromptChecks<'a>,
    pub(super) tab: Option<TerminalTab>,
    pub(super) terminal: Terminal,
    pub(super) print_wait: PrintWait,
    pub(super) terminal_can_suggest: bool,
    pub(super) composer: Option<tui::Composer>,
    pub(super) routing_state: crate::sessions::ConversationState,
    pub(super) routed_prompt_check: Option<sdk_hooks::Check>,
    pub(super) respond_to_bash_commands: bool,
    pub(super) use_routing: bool,
    pub(super) compaction: bool,
    pub(super) api: Api,
    pub(super) final_model: FinalModel,
}

pub(super) struct CommandsContext<'a, 'm, 's> {
    pub(super) options: &'a LaunchOptions,
    pub(super) identity: &'a SessionIdentity,
    pub(super) name: &'a mut Option<String>,
    pub(super) workspace: &'m WorkspaceSettings,
    pub(super) opening: &'m SessionOpening,
    pub(super) files: &'a mut FileState,
    pub(super) mcp: &'m McpSetup,
    pub(super) cli: &'a mut LaunchCli,
    pub(super) pricing: &'a Pricing,
    pub(super) tool_selection: &'a tool_selection::Selection,
    pub(super) store: &'a Option<managed_sessions::Store>,
    pub(super) status_worktree: &'a Option<tui::StatusWorktree>,
    pub(super) resume_options: &'a Vec<OsString>,
    pub(super) initial_draft: &'a mut Option<String>,
    pub(super) session_output: &'a mut SessionOutput,
    pub(super) start: SessionStart<'s>,
    pub(super) eval_history: Option<Vec<noa_code_core::Message>>,
    pub(super) scope: &'a SessionScope,
    pub(super) plugin_setup: &'a PluginSetup,
    pub(super) task: &'a mut Option<tui::Task>,
    pub(super) session_agent: &'a Option<noa_code_agent::SessionAgent>,
    pub(super) startup_model: &'a mut StartupModel,
    pub(super) hooks: &'a mut SessionHooks,
    pub(super) task_start: &'a TaskStart,
    pub(super) session_prompt: &'a SessionPrompt,
    pub(super) controls: &'m SessionControls<'m>,
    pub(super) permission_controls: &'a permission_controls::Controls,
    pub(super) switch_hooks: model_switch_hooks::ModelSwitchHooks,
    pub(super) plugin_reload: &'m PluginReload<'m>,
    pub(super) tools: &'a BaseTools,
    pub(super) tool_specs: &'a ToolSpecs<'a>,
    pub(super) models: &'a mut ModelSetup<'m>,
    pub(super) state: &'a mut StartupState,
    pub(super) sdk_init: &'a SdkInit<'a>,
    pub(super) early_start_hook: Option<(sdk_hooks::StartSource, bool)>,
    pub(super) wake_for_peers: bool,
    pub(super) background: &'a background_tasks::Tasks,
    pub(super) session_end: &'a mut Option<(PathBuf, DirectorySettings, EndReason)>,
    pub(super) stream: &'a mut Option<print_input::Stream>,
    pub(super) custom_worktree: &'a mut Option<worktree::hooks::Launch>,
    pub(super) active_telemetry: &'a mut Option<telemetry::Telemetry>,
}

pub(super) async fn start_session<'m, 's>(
    context: CommandsContext<'_, 'm, 's>,
) -> Result<SessionStartup<'m, 's>, ExitCode> {
    let CommandsContext {
        options,
        identity,
        name,
        workspace,
        opening,
        files,
        mcp,
        cli,
        pricing,
        tool_selection,
        store,
        status_worktree,
        resume_options,
        initial_draft,
        session_output,
        start,
        eval_history,
        scope,
        plugin_setup,
        task,
        session_agent,
        startup_model,
        hooks,
        task_start,
        session_prompt,
        controls,
        permission_controls,
        switch_hooks,
        plugin_reload,
        tools,
        tool_specs,
        models,
        state,
        sdk_init,
        early_start_hook,
        wake_for_peers,
        background,
        session_end,
        stream,
        custom_worktree,
        active_telemetry,
    } = context;
    let LaunchOptions {
        explorer,
        slash_commands,
        interactive,
        interactive_terminal,
        streamed_input,
        ..
    } = *options;
    let settings = &workspace.settings;
    let directories = &settings.directories;
    let permission_rules = &settings.permissions;
    let saved_config = opening.original_config.as_ref();
    let prepare_sdk_init = |output: &mut print_output::Output,
                            selection: (Backend, &str),
                            names: Vec<String>,
                            fast: model_controls::FastModeStatus,
                            api: Option<&providers::Api>| {
        sdk_init.prepare(output, selection, names, fast, api)
    };
    let startup_peer_pending = || peer_pending(wake_for_peers, &mcp.mcp_connections);
    let startup_tool_specs = || tool_specs.specs();
    let start = match print_commands::run_local_print_commands(print_commands::LocalPrintContext {
        options,
        automatic_resume: &task_start.automatic_resume,
        cli,
        command_model: &mut startup_model.command_model,
        command_start: models.command_start,
        compaction_allowed: models.compaction_allowed,
        config_controls: &mut models.config_controls,
        configured_model: state.configured_model.take(),
        context_files: &controls.context_files,
        custom_worktree,
        cwd: &opening.cwd,
        directories,
        early_start_hook,
        first_session_id: &session_output.first_session_id,
        ide_session: &mcp.ide_session,
        input_event: &mut state.input_event,
        launch_source: opening.launch_source,
        mcp_connections: &mcp.mcp_connections,
        model: &startup_model.model,
        model_controls: &mut models.model_controls,
        name: &mut *name,
        permission_controls,
        permission_rules,
        plugin_reload,
        prepare_sdk_init: &prepare_sdk_init,
        pricing,
        recorded_system: &session_prompt.recorded_system,
        resume_hook_start: &mut models.resume_hook_start,
        save_next: &mut session_output.save_next,
        saved_config,
        sdk_turn_init: state.sdk_turn_init,
        session_agent,
        session_path: &identity.session_path,
        settings,
        start,
        startup_backend: task_start.startup_backend,
        startup_deferred: files.startup_deferred,
        startup_goal: &mut state.startup_goal,
        startup_peer_pending,
        startup_schedules: state.startup_schedules,
        startup_tool_specs,
        store,
        stream,
        structured_output: &mut session_output.structured_output,
        styles: &controls.styles,
        supplied_initial_message: task_start.supplied_initial_message,
        system: &session_prompt.system,
        task,
        unrecorded_new_prompt: session_prompt.unrecorded_new_prompt,
        wake_for_peers,
    })
    .await
    {
        Ok(start) => start,
        Err(code) => return Err(code),
    };
    let initial_local_command =
        match startup_commands::run_startup_commands(startup_commands::StartupCommandContext {
            options,
            command_model: &mut startup_model.command_model,
            config_controls: &mut models.config_controls,
            context_files: &controls.context_files,
            cwd: &opening.cwd,
            directories,
            model: &startup_model.model,
            model_controls: &mut models.model_controls,
            model_menu: &state.model_menu,
            permission_controls,
            plugin_reload,
            saved_config,
            settings,
            start: &start,
            styles: &controls.styles,
            task,
        })
        .await
        {
            Ok(value) => value,
            Err(code) => return Err(code),
        };
    let prompt_checks = sdk_hooks::PromptChecks {
        directories,
        skills: &controls.context_files,
        mcp: &mcp.mcp_connections,
        cwd: &opening.cwd,
        interactive: interactive_terminal,
        slash_commands,
    };
    let defer_initial_prompt = directories.has_prompt_hooks()
        || stream
            .as_ref()
            .is_some_and(|stream| stream.hooks().has_prompt());
    if !defer_initial_prompt
        && !explorer
        && let Some(task) = &mut *task
        && task.bound_command.is_none()
        && (!slash_commands
            || (model_controls::Command::parse(&task.text).is_none()
                && background_tasks::Command::parse(&task.text).is_none()
                && usage_view::command(&task.text).is_none()
                && tui::color_command(&task.text).is_none()
                && !plugin_reload.local_doctor(&task.text)
                && mcp::SlashCommand::parse(&task.text).is_none()
                && !ide::command(&task.text)))
        && let Err(error) = task.apply_project_skill(&controls.context_files)
    {
        return Err(fail(&format!("cannot load skill: {error}")));
    }
    if !defer_initial_prompt
        && !streamed_input
        && slash_commands
        && let Some(initial) = &mut *task
        && let Err(error) = mcp.mcp_connections.expand_prompt(initial).await
    {
        let report = format!(
            "Cannot load MCP prompt: {}",
            tui::safe_text(&error.to_string())
        );
        if !interactive {
            return Err(fail(&report));
        }
        eprintln!("{report}");
        *task = None;
    }

    let terminal_setup::TerminalSetup {
        tab,
        mut terminal,
        print_wait,
        terminal_can_suggest,
        mut composer,
        mut routing_state,
        mut routed_prompt_check,
        respond_to_bash_commands,
        use_routing,
        worker_api_is_configured,
    } = match terminal_setup::prepare_terminal(terminal_setup::TerminalSetupContext {
        options,
        active_telemetry,
        background,
        cli,
        command_model: &startup_model.command_model,
        context_files: &controls.context_files,
        cwd: &opening.cwd,
        diff_workspace: &files.diff_workspace,
        eval_history,
        file_rewind: files.file_rewind.take(),
        first_session_id: &session_output.first_session_id,
        ide_session: &mcp.ide_session,
        initial_draft,
        launch_source: opening.launch_source,
        mcp_connections: &mcp.mcp_connections,
        model: &startup_model.model,
        model_controls: &models.model_controls,
        permission_rules,
        prompt_options: &session_prompt.prompt_options,
        saved_config,
        settings,
        start: &start,
        startup_goal: std::mem::take(&mut state.startup_goal),
        stream,
        structured_output: session_output.structured_output.take(),
        switch_hooks,
        task,
        unrecorded_new_prompt: session_prompt.unrecorded_new_prompt,
        use_git_snapshot: session_prompt.use_git_snapshot,
    }) {
        Ok(value) => value,
        Err(code) => return Err(code),
    };
    let (selection, compaction, mut api) =
        match execution_model::choose_execution_model(execution_model::ExecutionModelContext {
            options,
            advisor_enabled: workspace.advisor_enabled,
            background,
            background_shell: tools.background_shell,
            cli,
            command_model: &mut startup_model.command_model,
            composer: &mut composer,
            config_controls: &mut models.config_controls,
            context_files: &controls.context_files,
            cwd: &opening.cwd,
            defer_initial_prompt,
            diff_workspace: &files.diff_workspace,
            directories,
            first_session_id: &session_output.first_session_id,
            ide_session: &mcp.ide_session,
            initial_draft,
            launch_directories: &scope.launch_directories,
            mcp_connections: &mcp.mcp_connections,
            model: startup_model.model.take(),
            model_controls: &mut models.model_controls,
            model_menu: state.model_menu,
            permission_controls,
            permission_rules,
            plugin_reload,
            plugins: &plugin_setup.plugins,
            pricing,
            prompt_checks: &prompt_checks,
            recover_workspace: opening.recover_workspace,
            respond_to_bash_commands,
            resume_options,
            routed_prompt_check: &mut routed_prompt_check,
            routing_state: &mut routing_state,
            save_next: session_output.save_next,
            saved_config,
            session_end,
            settings,
            shell_tool: &tools.shell_tool,
            start: &start,
            startup_feedback: &mut hooks.startup_feedback,
            status_worktree,
            stream,
            styles: &controls.styles,
            system: &session_prompt.system,
            task,
            terminal: &mut terminal,
            use_routing,
        })
        .await
        {
            Ok(value) => value,
            Err(code) => return Err(code),
        };

    let final_model = Box::pin(model_finalize::finalize_model(
        model_finalize::FinalModelContext {
            options,
            cli,
            cwd: &opening.cwd,
            settings,
            saved_config,
            selection,
            command_model: startup_model.command_model.take(),
            access_request: &startup_model.access_request,
            worker_api_is_configured,
            use_routing,
            api: &mut api,
            terminal: &mut terminal,
            model_controls: &mut models.model_controls,
            session_model_selection: &hooks.session_model_selection,
            tool_selection,
            background,
        },
    ))
    .await?;
    Ok(SessionStartup {
        start,
        initial_local_command,
        prompt_checks,
        tab,
        terminal,
        print_wait,
        terminal_can_suggest,
        composer,
        routing_state,
        routed_prompt_check,
        respond_to_bash_commands,
        use_routing,
        compaction,
        api,
        final_model,
    })
}
