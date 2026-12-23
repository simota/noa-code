use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::SessionConfig;
use noa_code_tools::{Approval, ClaudePermissionMode, PermissionMode};

use super::super::options::LaunchCli;
use crate::mcp::Connections;
use crate::plugin_reload::PluginReload;
use crate::print_output::SubagentOutput;
use crate::providers::Api;
use crate::providers::Backend;
use crate::run_exit::fail;
use crate::runtime::{Runtime, Terminal};
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::startup_input::sdk_transcript_path;
use crate::{
    agent_profiles, auto_permission, config_controls, context_view, ide, managed_sessions, mcp,
    print_input, sdk_hooks, settings, tool_selection, tui,
};

pub(super) struct ToolHooks<'r> {
    pub(super) live_context: Option<Arc<std::sync::RwLock<context_view::Snapshot>>>,
    pub(super) prompt_hooks: Option<(sdk_hooks::Hooks, Option<mcp::sdk::Host>)>,
    pub(super) ide_review: Option<&'r ide::Session>,
    pub(super) subagent_output: Option<SubagentOutput>,
}

pub(super) struct ToolHooksContext<'a, 'r> {
    pub(super) agent_catalog: &'a Arc<agent_profiles::Catalog>,
    pub(super) api: &'a Api,
    pub(super) approve: Approval,
    pub(super) bypass_available: bool,
    pub(super) can_delegate: bool,
    pub(super) cli: &'a LaunchCli,
    pub(super) compact: &'a Option<String>,
    pub(super) composer: &'a mut Option<tui::Composer>,
    pub(super) config_controls: &'a config_controls::Controls<'a>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) cwd: &'a PathBuf,
    pub(super) deny_unanswered_permissions: bool,
    pub(super) directories: &'a DirectorySettings,
    pub(super) ide_session: &'r Option<ide::Session>,
    pub(super) interactive_terminal: bool,
    pub(super) local_questions: bool,
    pub(super) mcp_connections: &'a Connections,
    pub(super) mcp_permission_prompt: &'a Option<String>,
    pub(super) permission_host: bool,
    pub(super) permission_rules: &'a Arc<noa_code_tools::PermissionRules>,
    pub(super) permissions: PermissionMode,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) print: bool,
    pub(super) provider: Backend,
    pub(super) runtime: &'a Runtime,
    pub(super) session_config: &'a SessionConfig,
    pub(super) settings: &'a settings::Settings,
    pub(super) slash_commands: bool,
    pub(super) state: &'a ConversationState,
    pub(super) stream: &'a mut Option<print_input::Stream>,
    pub(super) terminal: &'a mut Terminal,
    pub(super) tool_selection: &'a tool_selection::Selection,
}

pub(super) fn install_tool_hooks<'r>(
    context: ToolHooksContext<'_, 'r>,
) -> Result<ToolHooks<'r>, ExitCode> {
    let ToolHooksContext {
        agent_catalog,
        api,
        approve,
        bypass_available,
        can_delegate,
        cli,
        compact,
        mut composer,
        config_controls,
        context_files,
        cwd,
        deny_unanswered_permissions,
        directories,
        ide_session,
        interactive_terminal,
        local_questions,
        mcp_connections,
        mcp_permission_prompt,
        permission_host,
        permission_rules,
        permissions,
        plugin_reload,
        print,
        provider,
        runtime,
        session_config,
        settings,
        slash_commands,
        state,
        stream,
        terminal,
        tool_selection,
    } = context;
    let live_context = (stream.is_some() || slash_commands && composer.is_some()).then(|| {
        let snapshot = context_view::Snapshot::from_history(
            &runtime.agent.system_prompt(),
            context_view::available_specs(&runtime.agent.tools)
                .chain(context_view::available_specs(&terminal.mcp_tools())),
            &state.history.0,
            state.journal.context(),
        );
        context_view::Live::new(std::sync::RwLock::new(snapshot))
    });
    terminal.live_context = live_context.clone().filter(|_| compact.is_none());
    if let Some(composer) = &mut composer {
        composer.working_context = live_context.clone();
    }
    let sdk_prompt_hooks = stream.as_ref().filter(|stream| stream.hooks().has_prompt());
    let prompt_hooks = (directories.has_prompt_hooks() || sdk_prompt_hooks.is_some()).then(|| {
        sdk_prompt_hooks.map_or_else(
            || (sdk_hooks::Hooks::default(), None),
            |stream| (stream.hooks().clone(), Some(stream.mcp_host())),
        )
    });
    let default_hooks = sdk_hooks::Hooks::default();
    let hooks = stream
        .as_ref()
        .map_or(&default_hooks, |stream| stream.hooks());
    let subagent_hooks = can_delegate
        && directories.profile_hooks_enabled()
        && agent_catalog.has_profile_hooks(&runtime.agent.additional_directories);
    permission_rules.configure_plan_shell(
        permissions != PermissionMode::ReadOnly && settings.plan_auto_mode_preference().0,
        !print && interactive_terminal && bypass_available,
    );
    let auto_classifier = runtime
        .permissions
        .needs_auto_classifier(interactive_terminal || stream.is_some())
        .then(|| {
            let policy = settings.auto_mode_policy(
                stream
                    .as_ref()
                    .and_then(print_input::Stream::auto_mode_flag),
            );
            permission_rules.set_classify_all_shell(policy.classify_all_shell);
            auto_permission::Classifier::for_session(
                provider,
                api.clone(),
                settings,
                &session_config.model,
                terminal.background.clone(),
                policy,
            )
        });
    let approval_terminal = interactive_terminal && io::stderr().is_terminal();
    let review_file_changes = approval_terminal
        && !print
        && ["edit", "write"]
            .into_iter()
            .any(|tool| tool_selection.permits(tool));
    let ide_review = ide_session
        .as_ref()
        .filter(|_| review_file_changes && settings.diff_tool().0 == settings::DiffTool::Auto);
    let timed_removals = approval_terminal
        && (bypass_available
            || permission_rules.active_mode() == Some(ClaudePermissionMode::Auto)
            || permission_rules.reviews_plan_shell());
    let subagent_output = terminal.structured_output.as_ref().and_then(|output| {
        let forward_text = cli.forward_subagent_text
            || settings
                .model_environment("CLAUDE_CODE_FORWARD_SUBAGENT_TEXT")
                .as_deref()
                .is_some_and(settings::enabled_switch);
        output.subagent_output(forward_text)
    });
    let needs_hook_session = subagent_output.is_some()
        || mcp_permission_prompt.is_some()
        || mcp_connections.channels_enabled()
        || review_file_changes
        || deny_unanswered_permissions
        || subagent_hooks
        || auto_classifier.is_some()
        || timed_removals
        || local_questions && tool_selection.permits(noa_code_tools::AskUserQuestion::NAME)
        || approval_terminal
            && !print
            && plugin_reload.doctor_enabled
            && runtime.permissions.local_permission_path().is_some()
        || context_files.has_skill_hooks()
        || directories.has_turn_hooks(sdk_hooks::MESSAGE_DISPLAY)
        || terminal.telemetry.is_enabled();
    let extra_hook_session = if needs_hook_session && terminal.structured_output.is_none() {
        match directories.ensure_hook_session() {
            Ok(id) => Some(id),
            Err(error) => return Err(fail(&format!("cannot prepare tool hooks: {error}"))),
        }
    } else {
        None
    };
    terminal.tool_hooks = hooks.tool_interceptor(
        permission_host || needs_hook_session || cli.background_input.is_some(),
        directories,
        || {
            let session_id = terminal
                .structured_output
                .as_ref()
                .map(|output| output.session_id().to_owned())
                .or(extra_hook_session)
                .or_else(|| directories.session_id())
                .expect("session with tool hooks has an ID");
            let transcript_path = sdk_transcript_path(&session_id, state.journal.path());
            if auto_classifier.is_some()
                && (state.journal.is_saved()
                    || !cli.fork_session && state.journal.source_identity().is_some())
                && let Err(error) = managed_sessions::state_directory().and_then(|directory| {
                    runtime
                        .permissions
                        .attach_git_history(&session_id, &state.journal, &directory)
                })
            {
                eprintln!("Cannot restore Git session history: {error}");
            }
            sdk_hooks::ToolSession {
                host: stream.as_ref().map(|stream| stream.mcp_host()),
                auto_fallback: runtime.permissions.auto_fallback(&session_id),
                session_id,
                transcript_path,
                cwd: cwd.clone(),
                permissions: runtime.permissions.clone(),
                rules: permission_rules.clone(),
                permission_host,
                mcp_permission_prompt: mcp_permission_prompt.clone(),
                deny_unanswered_permissions,
                approve,
                print,
                approval_terminal,
                mcp: mcp_connections.clone(),
                agent_type: session_config
                    .agent
                    .as_ref()
                    .map(|agent| agent.name.clone()),
                background: terminal.background.clone(),
                stop_hook_cap: settings.stop_hook_cap(),
                auto_classifier,
                auto_compaction: config_controls.auto_compaction_enabled(),
                compaction_disabled: settings.compaction_disabled(),
            }
        },
    );
    Ok(ToolHooks {
        live_context,
        prompt_hooks,
        ide_review,
        subagent_output,
    })
}
