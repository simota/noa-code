use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::{MessageLog, SessionConfig};
use noa_code_core::StopReason;
use noa_code_noa::TerminalTab;

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::background_tasks::Tasks;
use crate::mcp::Connections;
use crate::model_switch_hooks::ModelSwitchHooks;
use crate::paths::claude_config_dir;
use crate::print_input::FileRewind;
use crate::print_wait::PrintWait;
use crate::prompt_options::PromptOptions;
use crate::review::comparison::Workspace;
use crate::run_exit::fail;
use crate::runtime::Terminal;
use crate::sdk_hooks::StartSource;
use crate::session_start::SessionStart;
use crate::sessions::ConversationState;
use crate::telemetry::Telemetry;
use crate::{
    background_tasks, goal, ide, managed_sessions, model_controls, print_input, print_output,
    prompt_suggestions, sdk_hooks, sessions, settings, telemetry, tui,
};

pub(super) struct TerminalSetup {
    pub(super) tab: Option<TerminalTab>,
    pub(super) terminal: Terminal,
    pub(super) print_wait: PrintWait,
    pub(super) terminal_can_suggest: bool,
    pub(super) composer: Option<tui::Composer>,
    pub(super) routing_state: ConversationState,
    pub(super) routed_prompt_check: Option<sdk_hooks::Check>,
    pub(super) respond_to_bash_commands: bool,
    pub(super) use_routing: bool,
    pub(super) worker_api_is_configured: bool,
}

pub(super) struct TerminalSetupContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) active_telemetry: &'a mut Option<Telemetry>,
    pub(super) background: &'a Tasks,
    pub(super) cli: &'a mut LaunchCli,
    pub(super) command_model: &'a Option<String>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) cwd: &'a PathBuf,
    pub(super) diff_workspace: &'a Option<Arc<Workspace>>,
    pub(super) eval_history: Option<Vec<noa_code_core::Message>>,
    pub(super) file_rewind: Option<FileRewind>,
    pub(super) first_session_id: &'a Option<String>,
    pub(super) ide_session: &'a Option<ide::Session>,
    pub(super) initial_draft: &'a mut Option<String>,
    pub(super) launch_source: StartSource,
    pub(super) mcp_connections: &'a Connections,
    pub(super) model: &'a Option<String>,
    pub(super) model_controls: &'a model_controls::Controls<'a>,
    pub(super) permission_rules: &'a Arc<noa_code_tools::PermissionRules>,
    pub(super) prompt_options: &'a Arc<PromptOptions>,
    pub(super) saved_config: Option<&'a SessionConfig>,
    pub(super) settings: &'a settings::Settings,
    pub(super) start: &'a SessionStart<'a>,
    pub(super) startup_goal: goal::Session,
    pub(super) stream: &'a mut Option<print_input::Stream>,
    pub(super) structured_output: Option<print_output::Output>,
    pub(super) switch_hooks: ModelSwitchHooks,
    pub(super) task: &'a Option<tui::Task>,
    pub(super) unrecorded_new_prompt: bool,
    pub(super) use_git_snapshot: bool,
}

pub(super) fn prepare_terminal(
    context: TerminalSetupContext<'_>,
) -> Result<TerminalSetup, ExitCode> {
    let TerminalSetupContext {
        options,
        active_telemetry,
        background,
        cli,
        command_model,
        context_files,
        cwd,
        diff_workspace,
        eval_history,
        file_rewind,
        first_session_id,
        ide_session,
        initial_draft,
        launch_source,
        mcp_connections,
        model,
        model_controls,
        permission_rules,
        prompt_options,
        saved_config,
        settings,
        start,
        startup_goal,
        stream,
        structured_output,
        switch_hooks,
        task,
        unrecorded_new_prompt,
        use_git_snapshot,
    } = context;
    let LaunchOptions {
        auto_route,
        ref credential_socket,
        explorer,
        format,
        interactive,
        interactive_terminal,
        print,
        rich,
        slash_commands,
        streamed_input,
        usage,
        ..
    } = *options;
    let tab = (interactive_terminal && !print && io::stderr().is_terminal()).then(|| {
        TerminalTab::enter(
            !settings.terminal_title_disabled(),
            settings.terminal_progress_preference().0,
        )
    });
    if tab.as_ref().is_some_and(TerminalTab::needs_probe) {
        tui::terminal_events::request_program_status();
    }
    let mut terminal = Terminal::new(rich, usage, print, structured_output);
    terminal.structured_attempts = settings.structured_output_attempts();
    terminal.switch_models_on_flag = settings.switch_models_on_flag();
    terminal.cost_warnings = !settings.cost_warnings_disabled();
    terminal.telemetry = init_session_telemetry(
        settings,
        interactive,
        if cli.continue_latest {
            "continue"
        } else if launch_source == sdk_hooks::StartSource::Resume {
            "resume"
        } else {
            "fresh"
        },
        first_session_id.as_deref(),
        cwd,
        prompt_options
            .replacement
            .0
            .clone()
            .or_else(|| prompt_options.appendix.0.clone()),
        active_telemetry,
    );
    if rich {
        terminal.footer_links = settings.footer_links();
    }
    if !print && io::stdout().is_terminal() {
        terminal
            .response_line
            .set_max_prose_width(settings.max_prose_width());
        let options = settings.terminal_options();
        terminal.response_line.set_markdown_styles(
            rich && options.code_highlighting,
            rich && options.strikethrough,
        );
    }
    terminal.pr_url_template = settings.pr_url_template().map(Into::into);
    terminal.ide = ide_session.clone();
    terminal.model_diagnostics = model_controls.model_diagnostics.clone();
    if !rich && let Some(draft) = initial_draft.take() {
        terminal.plain.append(&draft);
    }
    terminal.goal = startup_goal;
    terminal.goal_worker_input = cli.background_input.clone();
    terminal.diff_workspace = diff_workspace
        .clone()
        .map(|workspace| (workspace, permission_rules.clone()));
    terminal.verbose_display = !print && cli.verbose;
    if !print {
        terminal.verbose_output = settings.verbose_output(cli.verbose);
    }
    terminal.model_cache = switch_hooks.cache.clone();
    terminal.model_switch_hooks = Some(switch_hooks);
    if let Some(stream) = &stream {
        terminal.file_read_state = stream.file_read_state().clone();
    }
    if let Some(saved) = start.continuing_snapshot()
        && let Err(error) = terminal.restore_file_reads(&saved.context)
    {
        return Err(fail(&format!("cannot restore file read history: {error}")));
    }
    terminal.mcp = Some(mcp_connections.clone());
    terminal.usage_skills = Some(Box::new(context_files.clone()));
    if !explorer && use_git_snapshot && settings.git_instructions_enabled() {
        terminal.git_snapshot_rules = Some(permission_rules.clone());
    }
    terminal.file_rewind = file_rewind;
    terminal.background = background.clone();
    background.set_progress_summary_policy(background_tasks::AgentProgressSummaryPolicy {
        sdk_enabled: false,
        disabled_by_env: settings.agent_progress_summaries_disabled(),
    });
    terminal.live_background = interactive_terminal && !streamed_input;
    let print_wait = PrintWait {
        ceiling: settings.print_background_ceiling(),
        show_notice: io::stderr().is_terminal()
            && (format == print_output::Format::Text || !io::stdout().is_terminal()),
        allow_wakeup: !streamed_input,
        checkin: std::sync::Mutex::new(settings.worker_checkin_schedule()),
    };
    terminal.slash_commands = slash_commands;
    let terminal_can_suggest =
        interactive_terminal && !print && (rich || tui::plain::Composer::available());
    if terminal_can_suggest
        && task.is_none()
        && saved_config.is_none()
        && !permission_rules.planning()
        && settings.prompt_suggestion_preference().0
    {
        let directory = cwd.clone();
        terminal
            .prompt_suggestion
            .start(async move { prompt_suggestions::initial_example(&directory).await });
    }
    let composer = None;
    let mut routing_state =
        sessions::ConversationState::with_prompt_state(None, unrecorded_new_prompt);
    routing_state.persistence_disabled = cli.no_session_persistence;
    routing_state.visited_transcripts = std::mem::take(&mut cli.visited_transcripts)
        .into_iter()
        .collect();
    if let Some(messages) = eval_history {
        for (index, message) in messages.iter().enumerate() {
            let stop = (index + 1 == messages.len()).then_some(&StopReason::EndTurn);
            if let Err(error) = routing_state.journal.append(message, stop) {
                return Err(fail(&format!("Cannot seed eval history: {error}")));
            }
        }
        routing_state.history = (messages, Some(StopReason::EndTurn));
    }
    let routed_prompt_check = None;
    let respond_to_bash_commands = settings.respond_to_bash_commands();
    let use_routing =
        auto_route && saved_config.is_none() && model.is_none() && command_model.is_none();
    let worker_api_is_configured = credential_socket.is_some();
    Ok(TerminalSetup {
        tab,
        terminal,
        print_wait,
        terminal_can_suggest,
        composer,
        routing_state,
        routed_prompt_check,
        respond_to_bash_commands,
        use_routing,
        worker_api_is_configured,
    })
}

#[inline(never)]
fn init_session_telemetry(
    settings: &settings::Settings,
    interactive: bool,
    start_type: &str,
    session_id: Option<&str>,
    cwd: &Path,
    user_system_prompt: Option<String>,
    active_telemetry: &mut Option<telemetry::Telemetry>,
) -> telemetry::Telemetry {
    let session_id = session_id
        .map(str::to_owned)
        .or_else(|| settings.directories.current_session_id())
        .unwrap_or_else(|| managed_sessions::random_session_id().unwrap_or_default());
    let telemetry = telemetry::Telemetry::new(
        settings.telemetry_config(interactive),
        session_id,
        cwd,
        claude_config_dir().as_deref(),
        user_system_prompt,
    );
    if telemetry.is_enabled() {
        telemetry.record_session_start(start_type);
        let (managed_sources, managed_behavior, managed_resolved) =
            settings.managed_settings_snapshot();
        telemetry.record_managed_settings_resolved(
            "startup",
            &managed_sources,
            managed_behavior,
            managed_resolved.as_ref(),
        );
        *active_telemetry = Some(telemetry.clone());
    }
    telemetry
}
