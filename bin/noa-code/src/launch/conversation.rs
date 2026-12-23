use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::SessionConfig;
use noa_code_tools::ProtectedPaths;

use super::agent_selection::{AgentCatalog, AgentSelection};
use super::arguments::{LaunchArguments, LaunchOptions};
use super::base_tools::{self, BaseTools};
use super::early_exits::TaskStart;
use super::mcp_startup::McpSetup;
use super::model_finalize::FinalModel;
use super::model_setup::{ModelSetup, StartupState};
use super::options::LaunchCli;
use super::permission_setup::PermissionSetup;
use super::plugin_setup::PluginSetup;
use super::sdk_startup::SdkInit;
use super::session_commands::SessionStartup;
use super::session_controls::SessionControls;
use super::session_hooks::SessionHooks;
use super::session_opening::{SessionIdentity, SessionOpening, SessionOutput};
use super::session_prompt::SessionPrompt;
use super::session_scope::SessionScope;
use super::workspace_settings::WorkspaceSettings;
use super::{
    agent_start, composer_setup, initial_command, session_records, session_setup, session_workers,
    tool_setup, turns,
};
use crate::plugin_reload::PluginReload;
use crate::prompt_turn::ForegroundDestination;
use crate::providers;
use crate::runtime::{Runtime, Terminal};
use crate::sdk_hooks::EndReason;
use crate::settings::DirectorySettings;
use crate::usage_view::Pricing;
use crate::{
    background_tasks, context_view, managed_sessions, model_controls, peer_messaging,
    permission_controls, print_input, profile, review, shutdown, side_questions, tool_selection,
    tui, worktree,
};

pub(super) struct ConversationContext<'a, 's, W> {
    pub(super) options: &'a LaunchOptions,
    pub(super) identity: &'a SessionIdentity,
    pub(super) name: &'a Option<String>,
    pub(super) workspace: &'a WorkspaceSettings,
    pub(super) opening: &'a SessionOpening,
    pub(super) access: &'a PermissionSetup,
    pub(super) protected: &'a ProtectedPaths,
    pub(super) catalog: &'a AgentCatalog,
    pub(super) mcp: &'a McpSetup,
    pub(super) controls: &'a SessionControls<'a>,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) sdk_init: &'a SdkInit<'a>,
    pub(super) cli: LaunchCli,
    pub(super) pricing: Pricing,
    pub(super) tool_selection: tool_selection::Selection,
    pub(super) arguments: LaunchArguments,
    pub(super) store: Option<managed_sessions::Store>,
    pub(super) status_worktree: Option<tui::StatusWorktree>,
    pub(super) resume_options: Vec<OsString>,
    pub(super) initial_draft: Option<String>,
    pub(super) session_output: SessionOutput,
    pub(super) pending_handoff: Option<String>,
    pub(super) scope: SessionScope,
    pub(super) profile: Option<profile::Profile>,
    pub(super) diff_workspace: Option<Arc<review::comparison::Workspace>>,
    pub(super) checkpoints: Option<noa_code_tools::checkpoints::FileCheckpoints>,
    pub(super) skip_deferred_on_resume: bool,
    pub(super) plugin_setup: PluginSetup,
    pub(super) agents: AgentSelection,
    pub(super) bypass_available: bool,
    pub(super) attached_peer_reviews: Option<peer_messaging::AttachedReviews>,
    pub(super) hooks: SessionHooks,
    pub(super) task_start: TaskStart,
    pub(super) mcp_startup: tokio::task::JoinSet<()>,
    pub(super) session_prompt: SessionPrompt,
    pub(super) permission_controls: permission_controls::Controls,
    pub(super) tools: BaseTools,
    pub(super) models: ModelSetup<'a>,
    pub(super) startup_state: StartupState,
    pub(super) config_changes: W,
    pub(super) startup: SessionStartup<'a, 's>,
    pub(super) background: &'a background_tasks::Tasks,
    pub(super) session_end: &'a mut Option<(PathBuf, DirectorySettings, EndReason)>,
    pub(super) stream: &'a mut Option<print_input::Stream>,
    pub(super) recording: &'a shutdown::Recording,
    pub(super) custom_worktree: &'a mut Option<worktree::hooks::Launch>,
    pub(super) foreground_destination: &'a mut Option<ForegroundDestination>,
}

pub(super) async fn run_conversation<W>(
    context: ConversationContext<'_, '_, W>,
) -> Result<ExitCode, ExitCode> {
    let ConversationContext {
        options,
        identity,
        name,
        workspace,
        opening,
        access,
        protected,
        catalog,
        mcp,
        controls,
        plugin_reload,
        sdk_init,
        cli,
        pricing,
        tool_selection,
        arguments:
            LaunchArguments {
                mcp_permission_prompt,
                structured_tool,
                subagent_appendix,
                review_model,
                explore_model,
                ..
            },
        store,
        status_worktree,
        resume_options,
        initial_draft,
        session_output:
            SessionOutput {
                mut save_next,
                mut first_session_id,
                ..
            },
        mut pending_handoff,
        scope:
            SessionScope {
                launch_directories,
                record_wakeups,
                missed_wakeup,
                legacy_tasks,
                ..
            },
        profile,
        diff_workspace,
        checkpoints,
        skip_deferred_on_resume,
        plugin_setup: PluginSetup { plugins, .. },
        agents:
            AgentSelection {
                agent_names,
                mut session_agent,
                mut task,
                ..
            },
        bypass_available,
        attached_peer_reviews: _attached_peer_reviews,
        hooks:
            SessionHooks {
                session_model_selection,
                startup_feedback,
                ..
            },
        task_start:
            TaskStart {
                after_initial_message,
                resume_paused_turn,
                automatic_resume,
                ..
            },
        mcp_startup: _mcp_startup,
        session_prompt:
            SessionPrompt {
                prompt_options,
                system,
                instruction_range,
                file_instructions,
                recorded_system,
                ..
            },
        permission_controls,
        tools:
            BaseTools {
                brief_tool,
                shell_tool,
                mcp_skill_source,
                can_delegate,
                available_shell,
                base_tools,
                background_bash_limits,
                tool_background_key,
                local_questions,
                mcp_background,
                mcp_tasks,
                carried_mcp_tasks,
                startup_mcp_tasks,
                mcp_restore,
                background_shell,
                parent_has_plan_file,
                ..
            },
        models:
            ModelSetup {
                resume_hook_start,
                carried_turn_fast,
                mut model_controls,
                mut config_controls,
                ..
            },
        startup_state:
            StartupState {
                sdk_turn_init,
                carried_shells,
                carried_agents,
                input_event,
                ..
            },
        config_changes: _config_changes,
        startup:
            SessionStartup {
                start,
                initial_local_command,
                prompt_checks,
                tab,
                mut terminal,
                print_wait,
                terminal_can_suggest,
                mut composer,
                mut routing_state,
                routed_prompt_check,
                respond_to_bash_commands,
                use_routing,
                compaction,
                api,
                final_model:
                    FinalModel {
                        provider,
                        model,
                        effort,
                    },
                ..
            },
        background,
        session_end,
        stream,
        recording,
        custom_worktree,
        foreground_destination,
    } = context;
    let LaunchOptions {
        interactive,
        ref setting_sources,
        ..
    } = *options;
    let cwd = &opening.cwd;
    let launch_source = opening.launch_source;
    let mode = workspace.mode;
    let settings = &workspace.settings;
    let directories = &settings.directories;
    let permission_rules = &settings.permissions;
    let saved_config = opening.original_config.as_ref();
    let tool_setup::ToolSetup {
        review_allowed,
        reviewer,
        verification,
        mut tools,
        subagent_followups,
        save_subagents,
        skill_runner,
        instruct_structured_output,
        sdk_agent_tools,
    } = match tool_setup::assemble_tools(tool_setup::ToolSetupContext {
        options,
        agent_catalog: &catalog.agent_catalog,
        api: &api,
        available_shell: &available_shell,
        background,
        background_bash_limits,
        background_shell,
        base_tools,
        brief_tool,
        can_delegate,
        verification_plan: controls.verification_plan.clone(),
        cli: &cli,
        context_files: &controls.context_files,
        cwd: &opening.cwd,
        directories,
        explore_model,
        file_instructions: &file_instructions,
        ide_session: &mcp.ide_session,
        instruction_range: &instruction_range,
        language_servers: &controls.language_servers,
        legacy_tasks,
        load_skills: controls.load_skills,
        max_turns: workspace.max_turns,
        mcp_connections: &mcp.mcp_connections,
        mcp_skill_source,
        model: &model,
        model_controls: &model_controls,
        parent_has_plan_file,
        permission_notifications: &mcp.permission_notifications,
        permission_rules,
        permissions: access.permissions,
        profile: &profile,
        protected,
        provider,
        recording,
        review_model: &review_model,
        session_agent: &mut session_agent,
        session_model_selection,
        setting_sources: setting_sources.as_deref(),
        settings,
        stream,
        structured_tool,
        subagent_appendix,
        system: &system,
        terminal: &mut terminal,
        tool_background_key: &tool_background_key,
        tool_selection: &tool_selection,
        web_kinds: || base_tools::web_kinds(settings),
    }) {
        Ok(value) => value,
        Err(code) => return Err(code),
    };
    let session_setup::SessionSetup {
        record_model,
        saved_config_permission_changed,
        unrecorded_new_prompt,
        mut session_config,
        end_conversation,
        saved_code_mode,
        code_mode_state,
        workflow_registry,
        session,
    } = match session_setup::prepare_session(session_setup::SessionSetupContext {
        options,
        api: &api,
        background,
        cli: &cli,
        compaction,
        cwd: &opening.cwd,
        directories,
        effort,
        instruct_structured_output,
        model,
        model_controls: &model_controls,
        permission_controls: &permission_controls,
        permission_rules,
        plugin_reload,
        plugins: &plugins,
        provider,
        recorded_system,
        routing_state: &mut routing_state,
        saved_config,
        session_agent,
        session_path: &identity.session_path,
        settings,
        skill_runner: &skill_runner,
        start,
        task: &mut task,
        tool_selection: &tool_selection,
        tools: &mut tools,
        use_routing,
    }) {
        Ok(value) => value,
        Err(code) => return Err(code),
    };
    let agent_start::AgentStart {
        forks,
        agent,
        clears_on_start,
        mut state,
    } = match agent_start::build_agent(agent_start::AgentContext {
        options,
        agent_names,
        api: &api,
        cli: &cli,
        code_mode_state: &code_mode_state,
        cwd: &opening.cwd,
        directories,
        file_instructions,
        max_turns: workspace.max_turns,
        mcp_connections: &mcp.mcp_connections,
        model_controls: &model_controls,
        permission_controls: &permission_controls,
        permission_rules,
        prompt_options: &prompt_options,
        provider,
        recording,
        routing_state,
        saved_code_mode,
        sdk_turn_init,
        session,
        session_config: &session_config,
        settings,
        stream,
        styles: &controls.styles,
        subagent_followups: &subagent_followups,
        system,
        task: &task,
        terminal: &mut terminal,
        tools,
        unrecorded_new_prompt,
        use_routing,
    }) {
        Ok(value) => value,
        Err(code) => return Err(code),
    };
    session_records::record_session_state(session_records::SessionRecordContext {
        options,
        background,
        carried_mcp_tasks,
        context_files: &controls.context_files,
        custom_rebind: opening.custom_rebind,
        custom_worktree,
        cwd: &opening.cwd,
        directories,
        foreground_handoff: identity.foreground_handoff,
        mcp_connections: &mcp.mcp_connections,
        mcp_restore,
        missed_wakeup,
        name,
        permission_controls: &permission_controls,
        permission_named_at_launch: access.permission_named_at_launch,
        record_model,
        record_wakeups,
        recover_workspace: opening.recover_workspace,
        saved_config,
        saved_config_permission_changed,
        session_config: &session_config,
        startup_feedback,
        startup_mcp_tasks,
        state: &mut state,
        terminal: &mut terminal,
        use_routing,
    })
    .await?;
    composer_setup::prepare_composer(composer_setup::ComposerContext {
        options,
        advisor_enabled: workspace.advisor_enabled,
        api: &api,
        background,
        cli: &cli,
        code_mode_state: &code_mode_state,
        composer: &mut composer,
        context_files: &controls.context_files,
        cwd: &opening.cwd,
        diff_workspace: &diff_workspace,
        directories,
        ide_session: &mcp.ide_session,
        initial_draft,
        launch_directories: &launch_directories,
        mcp_connections: &mcp.mcp_connections,
        model_controls: &model_controls,
        permission_controls: &permission_controls,
        provider,
        session_config: &session_config,
        settings,
        state: &state,
        status_worktree,
        tab: &tab,
        task: &task,
        terminal: &terminal,
        use_routing,
    })?;

    let mut runtime = Runtime {
        agent,
        forks,
        skill_runner,
        verification,
        reviewer,
        review_allowed,
        patterns: profile.map_or_else(Vec::new, |profile| profile.patterns),
        permissions: permission_controls,
        checkpoints: if interactive {
            config_controls.store()
        } else {
            checkpoints
        },
        workflows: workflow_registry,
        code_mode: code_mode_state,
    };
    let status = ExitCode::SUCCESS;
    let mut pending_findings = None;
    let mut side_thread = side_questions::Threads::new(terminal.response_line.max_prose_width());
    let session_workers::AttachedWorkers {
        _attached_preview,
        _attached_diff,
        attached_side,
    } = session_workers::start_attached_workers(session_workers::AttachedContext {
        options,
        cli: &cli,
        cwd,
        settings,
        diff_workspace: &diff_workspace,
        subagent_followups: &subagent_followups,
        journal: &state.journal,
        background,
    });
    let mut previous = None;
    initial_command::run_initial_command(initial_command::InitialCommandContext {
        options,
        api: &api,
        background,
        background_shell,
        composer: &mut composer,
        config_controls: &mut config_controls,
        context_files: &controls.context_files,
        custom_worktree,
        cwd: &opening.cwd,
        directories,
        first_session_id: &mut first_session_id,
        foreground_destination,
        initial_local_command,
        mcp_connections: &mcp.mcp_connections,
        mcp_restore,
        model_controls: &mut model_controls,
        pending_findings: &mut pending_findings,
        pending_handoff: &mut pending_handoff,
        permission_rules,
        plugin_reload,
        previous: &mut previous,
        provider,
        respond_to_bash_commands,
        resume_options: &resume_options,
        review_model: &review_model,
        runtime: &mut runtime,
        save_next: &mut save_next,
        session_config: &mut session_config,
        session_end,
        settings,
        shell_tool: &shell_tool,
        side_thread: &mut side_thread,
        state: &mut state,
        status,
        subagent_followups: &subagent_followups,
        task: &mut task,
        terminal: &mut terminal,
    })
    .await?;
    let pending_session_start = (!clears_on_start).then_some(launch_source);
    let pending_clear = None::<(&str, Option<String>)>;
    let prepare_turn_init = |terminal: &mut Terminal,
                             runtime: &Runtime,
                             config: &SessionConfig,
                             controls: &model_controls::Controls<'_>,
                             api: &providers::Api| {
        let tools = context_view::available_specs(&runtime.agent.tools)
            .chain(context_view::available_specs(&terminal.mcp_tools()))
            .map(|spec| spec.name)
            .collect();
        sdk_init.prepare(
            terminal.structured_output.as_mut().expect("stream output"),
            (provider, &config.model),
            tools,
            controls.fast_mode_status(provider),
            Some(api),
        );
    };
    let (schedule_plugin_update, plugin_updates) =
        session_workers::start_plugin_updates(options, mode, cwd, settings, plugin_reload);
    Ok(turns::run_turns(turns::TurnLoop {
        options,
        cli,
        background,
        session_end,
        stream,
        recording,
        custom_worktree,
        foreground_destination,
        mcp_permission_prompt,
        pricing,
        review_model,
        tool_selection,
        store,
        resume_options,
        save_next,
        first_session_id,
        pending_handoff,
        cwd: &opening.cwd,
        settings,
        record_wakeups,
        launch_directories,
        permissions: access.permissions,
        permission_rules,
        diff_workspace,
        skip_deferred_on_resume,
        plugins,
        agent_catalog: &catalog.agent_catalog,
        task,
        bypass_available,
        _attached_peer_reviews,
        after_initial_message,
        resume_paused_turn,
        automatic_resume,
        mcp_dialog: mcp.mcp_dialog,
        permission_notifications: &mcp.permission_notifications,
        notification_channel: mcp.notification_channel,
        mcp_connections: &mcp.mcp_connections,
        _mcp_startup,
        ide_session: &mcp.ide_session,
        directories,
        styles: &controls.styles,
        context_files: &controls.context_files,
        plugin_reload,
        background_shell,
        mcp_restore,
        mcp_tasks,
        mcp_background,
        local_questions,
        tool_background_key,
        can_delegate,
        shell_tool,
        config_controls,
        model_controls,
        carried_turn_fast,
        resume_hook_start,
        input_event,
        carried_agents,
        carried_shells,
        sdk_turn_init,
        _config_changes,
        prompt_checks,
        tab,
        terminal,
        print_wait,
        terminal_can_suggest,
        composer,
        routed_prompt_check,
        respond_to_bash_commands,
        api,
        provider,
        subagent_followups,
        save_subagents,
        sdk_agent_tools,
        session_config,
        end_conversation,
        state,
        runtime,
        status,
        pending_findings,
        side_thread,
        _attached_preview,
        _attached_diff,
        attached_side,
        previous,
        pending_session_start,
        pending_clear,
        prepare_turn_init,
        schedule_plugin_update,
        plugin_updates,
    })
    .await)
}
