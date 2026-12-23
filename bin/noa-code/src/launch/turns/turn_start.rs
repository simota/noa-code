use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::{EndConversation, Observer, SessionConfig};
use noa_code_core::StopReason;
use noa_code_noa::TerminalTab;
use noa_code_tools::Approval;

use super::super::options::LaunchCli;
use super::Flow;
use crate::agent_profiles::Followups;
use crate::agent_profiles::MainAgentTools;
use crate::background_tasks::Tasks;
use crate::goal_command::{GoalAction, apply_goal, write_goal_notice};
use crate::launch::turns::sdk_input;
use crate::mcp::Connections;
use crate::plugin_reload::{PluginReload, activate_pending_plugins};
use crate::print_notices::write_print_report;
use crate::print_wait::PrintWait;
use crate::prompt_loop::update_tab_title;
use crate::providers::Api;
use crate::providers::Backend;
use crate::review::comparison::Workspace;
use crate::run_exit::{fail, finish_background_budget};
use crate::runtime::{Runtime, Terminal};
use crate::sdk_hooks::StartSource;
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::tui::Task;
use crate::{
    background_tasks, config_controls, doctor, goal, ide, managed_sessions, mcp, model_controls,
    output_styles, print_input, providers, settings, side_questions, tool_selection, tui,
    usage_view, workflows,
};

pub(super) struct TurnStart {
    pub(super) installing_carried_agents: bool,
    pub(super) resuming_interrupted_turn: bool,
    pub(super) resuming_paused_turn: bool,
    pub(super) resume_turn: Option<Task>,
    pub(super) compact: Option<String>,
}

pub(super) struct TurnStartContext<'a, 'b, 'c, F> {
    pub(super) api: &'a Api,
    pub(super) approve: Approval,
    pub(super) attached_side: &'a Option<side_questions::attached::Worker>,
    pub(super) automatic_resume: &'a mut Option<String>,
    pub(super) automatic_storage: bool,
    pub(super) background: &'a Tasks,
    pub(super) carried_agents: &'a Vec<background_tasks::agent_handoff::Carried>,
    pub(super) cli: &'a LaunchCli,
    pub(super) composer: &'a mut Option<tui::Composer>,
    pub(super) config_controls: &'a mut config_controls::Controls<'b>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) cwd: &'a PathBuf,
    pub(super) diff_workspace: &'a Option<Arc<Workspace>>,
    pub(super) directories: &'a DirectorySettings,
    pub(super) end_conversation: &'a Option<EndConversation>,
    pub(super) explorer: bool,
    pub(super) first_session_id: &'a mut Option<String>,
    pub(super) ide_session: &'a Option<ide::Session>,
    pub(super) input_event: &'a mut Option<(Option<String>, serde_json::Value)>,
    pub(super) interactive: bool,
    pub(super) interactive_terminal: bool,
    pub(super) mcp_connections: &'a Connections,
    pub(super) model_controls: &'a mut model_controls::Controls<'b>,
    pub(super) pending_clear: &'a mut Option<(&'c str, Option<String>)>,
    pub(super) pending_handoff: &'a mut Option<String>,
    pub(super) pending_session_start: &'a mut Option<StartSource>,
    pub(super) permission_rules: &'a Arc<noa_code_tools::PermissionRules>,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) plugins: &'a Arc<[noa_code_tools::LocalPlugin]>,
    pub(super) prepare_turn_init: &'a F,
    pub(super) pricing: &'a usage_view::Pricing,
    pub(super) print: bool,
    pub(super) print_wait: &'a PrintWait,
    pub(super) provider: Backend,
    pub(super) record_wakeups: bool,
    pub(super) resume_hook_start: &'a mut Option<tokio::sync::oneshot::Sender<()>>,
    pub(super) resume_paused_turn: &'a mut bool,
    pub(super) runtime: &'a mut Runtime,
    pub(super) save_next: &'a mut bool,
    pub(super) save_subagents: bool,
    pub(super) sdk_agent_tools: &'a mut MainAgentTools,
    pub(super) sdk_turn_init: bool,
    pub(super) session_config: &'a mut SessionConfig,
    pub(super) settings: &'a settings::Settings,
    pub(super) skip_deferred_on_resume: bool,
    pub(super) slash_commands: bool,
    pub(super) state: &'a mut ConversationState,
    pub(super) status: &'a mut ExitCode,
    pub(super) store: &'a Option<managed_sessions::Store>,
    pub(super) stream: &'a mut Option<print_input::Stream>,
    pub(super) streamed_input: bool,
    pub(super) styles: &'a output_styles::Styles<'a>,
    pub(super) subagent_followups: &'a Followups,
    pub(super) tab: &'a Option<TerminalTab>,
    pub(super) task: &'a mut Option<tui::Task>,
    pub(super) terminal: &'a mut Terminal,
    pub(super) tool_selection: &'a tool_selection::Selection,
}

pub(super) async fn begin_turn<F>(context: TurnStartContext<'_, '_, '_, F>) -> Flow<TurnStart>
where
    F: Fn(&mut Terminal, &Runtime, &SessionConfig, &model_controls::Controls<'_>, &providers::Api),
{
    let TurnStartContext {
        api,
        approve,
        attached_side,
        automatic_resume,
        automatic_storage,
        background,
        carried_agents,
        cli,
        mut composer,
        config_controls,
        context_files,
        cwd,
        diff_workspace,
        directories,
        end_conversation,
        explorer,
        first_session_id,
        ide_session,
        input_event,
        interactive,
        interactive_terminal,
        mcp_connections,
        model_controls,
        pending_clear,
        pending_handoff,
        pending_session_start,
        permission_rules,
        plugin_reload,
        plugins,
        prepare_turn_init,
        pricing,
        print,
        print_wait,
        provider,
        record_wakeups,
        resume_hook_start,
        resume_paused_turn,
        runtime,
        save_next,
        save_subagents,
        sdk_agent_tools,
        sdk_turn_init,
        session_config,
        settings,
        skip_deferred_on_resume,
        slash_commands,
        state,
        status,
        store,
        stream,
        streamed_input,
        styles,
        subagent_followups,
        tab,
        mut task,
        terminal,
        tool_selection,
    } = context;
    drop(terminal.idle_prompt.take());
    terminal.prompt_suggestion.dismiss();
    if let Some(composer) = &composer {
        composer.cancel_recap();
    }
    if !explorer {
        activate_pending_plugins(plugin_reload, state, terminal).await;
    }
    if background.spend().exhausted() {
        return Flow::Exit(finish_background_budget(terminal).await);
    }
    let installing_carried_agents = !carried_agents.is_empty();
    let resume_prompt = if installing_carried_agents {
        None
    } else {
        automatic_resume.take()
    };
    let resuming_interrupted_turn = resume_prompt.is_some();
    let resuming_paused_turn = !installing_carried_agents && std::mem::take(resume_paused_turn);
    let pending_original_prompt = state
        .history
        .0
        .last()
        .is_some_and(noa_code_core::Message::has_user_input);
    let mut resume_turn = resume_prompt
        .filter(|_| !pending_original_prompt)
        .map(|text| {
            if slash_commands
                && (settings.doctor_prompt_audit_enabled() && doctor::audit(&text).is_some()
                    || settings.debug_skill_enabled() && tui::split_command(&text).0 == "/debug")
            {
                tui::Task::from_user(text)
            } else {
                tui::Task::new(text)
            }
        });
    if let Some(task) = &mut resume_turn
        && let Err(error) =
            task.expand_builtin_prompt(settings, terminal.model_diagnostics.as_deref())
    {
        return Flow::Exit(fail(&error.to_string()));
    }
    match sdk_input::handle_sdk_input(sdk_input::SdkInputContext {
        api,
        approve,
        attached_side,
        automatic_storage,
        background,
        cli,
        config_controls,
        context_files,
        cwd,
        diff_workspace,
        directories,
        first_session_id,
        ide_session,
        input_event,
        installing_carried_agents,
        mcp_connections,
        model_controls,
        pending_clear,
        pending_handoff,
        pending_session_start,
        plugin_reload,
        plugins,
        prepare_turn_init: &prepare_turn_init,
        pricing,
        print_wait,
        provider,
        record_wakeups,
        resume_hook_start,
        resuming_interrupted_turn,
        resuming_paused_turn,
        runtime,
        save_next,
        sdk_agent_tools,
        sdk_turn_init,
        session_config,
        settings,
        skip_deferred_on_resume,
        slash_commands,
        state,
        status,
        store,
        stream,
        styles,
        subagent_followups,
        task,
        terminal,
    })
    .await
    {
        Flow::Proceed(()) => {}
        Flow::NextTurn => return Flow::NextTurn,
        Flow::Exit(code) => return Flow::Exit(code),
    }
    if let Some(prompt) = task.as_mut()
        && let Some(guidance) = workflows::prompt_workflow_guidance(&prompt.text, settings)
    {
        prompt.text.push_str("\n\n<system-reminder>");
        prompt.text.push_str(&guidance);
        prompt.text.push_str("</system-reminder>");
    }
    terminal.goal.sync(&state.journal);
    terminal.publish_goal(settings);
    if slash_commands
        && let Some(command) = task
            .as_ref()
            .filter(|task| !task.has_attachments() && task.scheduled.is_none())
            .and_then(|task| goal::command(&task.text))
    {
        match apply_goal(command, settings, terminal, state) {
            Ok(GoalAction::Notice(report)) => {
                if let Err(error) = write_goal_notice(terminal.structured_output.as_mut(), &report)
                {
                    return Flow::Exit(fail(&error.to_string()));
                }
                if streamed_input {
                    *task = None;
                    return Flow::NextTurn;
                }
                return Flow::Exit(ExitCode::SUCCESS);
            }
            Ok(GoalAction::Start(condition)) => {
                let notice = goal::status_of(Some(&condition));
                if cli.background_input.is_some() {
                    terminal.on_tool_notice(goal::notice(notice));
                } else {
                    eprintln!("{notice}");
                }
                *task = Some(tui::Task::new(goal::work_prompt(&condition)));
            }
            Err(error) => return Flow::Exit(fail(&error.to_string())),
        }
    }
    if streamed_input
        && !directories.has_prompt_hooks()
        && stream
            .as_ref()
            .is_none_or(|stream| !stream.hooks().has_prompt())
        && slash_commands
        && let Some(task) = &mut task
        && task.scheduled.is_none()
        && let Err(error) = mcp_connections.expand_prompt(task).await
    {
        let report = format!(
            "Cannot load MCP prompt: {}",
            tui::safe_text(&error.to_string())
        );
        let stop = StopReason::Other(report.clone());
        if let Err(error) = write_print_report(terminal.structured_output.as_mut(), &stop, &report)
        {
            return Flow::Exit(fail(&format!("cannot write the result: {error}")));
        }
        *status = ExitCode::FAILURE;
        return Flow::NextTurn;
    }
    terminal.mcp_search.prepare(
        mcp::search::Mode::for_model(settings, provider, &session_config.model),
        &state.history.0,
    );
    if let Some(tool) = &end_conversation {
        let name = EndConversation::NAME;
        let denied = tool_selection.denies(name) || !permission_rules.permits_tool(name);
        let other_tool = || {
            runtime
                .agent
                .tools
                .iter()
                .chain(&mcp_connections.model_tools())
                .any(|other| other.spec().name != name && other.available())
        };
        tool.set_enabled(
            task.as_ref().is_some_and(|task| task.scheduled.is_none())
                && EndConversation::supports_model(&settings.request_model(
                    provider,
                    &session_config.model,
                    false,
                ))
                && (!denied
                    || permission_rules.explicitly_allows_end_conversation()
                    || other_tool()),
        );
    }
    if !sdk_turn_init {
        let style = styles.apply_live_settings();
        if let Some(output) = &mut terminal.structured_output {
            output.set_output_style(style);
        }
    }
    let compact = task
        .as_ref()
        .filter(|task| slash_commands && task.scheduled.is_none() && !task.has_attachments())
        .and_then(|task| tui::compact_command(&task.text))
        .map(str::to_owned);
    if tab.is_some() && compact.is_none() {
        update_tab_title(state, settings, task.as_ref());
    }
    if compact.is_none() && task.as_ref().is_some_and(|task| task.scheduled.is_none()) {
        runtime.permissions.reset_removal_timeouts();
    }
    if compact.is_none()
        && tool_selection.permits("SendMessage")
        && let (Some(task), Some(peers)) = (&mut task, &mcp_connections.peers)
    {
        task.resolve_peer_mentions(peers);
    }
    if interactive
        && compact.is_none()
        && !directories.has_prompt_hooks()
        && let Some(task) = &mut task
    {
        mcp_connections.attach_resources(task).await;
    }
    if compact.is_none()
        && state.journal.is_saved()
        && let Err(error) = state.record_git_branch(cwd)
    {
        return Flow::Exit(fail(&format!("cannot save the Git branch: {error}")));
    }
    if compact.is_none() && std::mem::take(save_next) {
        let requested_id = first_session_id.take();
        let id = if interactive || !streamed_input && directories.has_lifecycle_hooks() {
            background
                .team_session_id()
                .or_else(|| directories.session_id())
                .or(requested_id)
        } else {
            requested_id
        };
        let store = store.as_ref().expect("automatic session store");
        if !state.journal.is_saved()
            && let Err(error) = state.save_managed(store, session_config, id.as_deref(), print)
        {
            return Flow::Exit(fail(&format!("cannot save the session: {error}")));
        }
    }
    if (interactive
        || streamed_input
        || directories.has_end_hooks()
        || directories.watching_files())
        && let Some(path) = state.journal.path()
    {
        directories.set_transcript(path.to_owned());
    }
    if task.as_ref().is_some_and(|task| task.scheduled.is_some())
        && let Err(error) = state
            .journal
            .record_scheduled_tasks(background.schedules().snapshot(record_wakeups))
    {
        return Flow::Exit(fail(&format!("cannot save scheduled tasks: {error}")));
    }
    if compact.is_none()
        && save_subagents
        && !cli.no_session_persistence
        && let Err(error) = subagent_followups.set_storage(&state.journal)
    {
        eprintln!("Cannot prepare saved subagents: {error}");
    }
    if compact.is_none()
        && let Some(task) = &task
    {
        if let Some(composer) = &mut composer {
            composer.bind_recall_recorder(&state.journal);
            composer.remember_task(task);
        } else if interactive_terminal && tui::plain::Composer::available() {
            terminal.plain.prepare_history(state, cwd, settings);
            terminal.plain.remember_task(task);
        }
    }
    Flow::Proceed(TurnStart {
        installing_carried_agents,
        resuming_interrupted_turn,
        resuming_paused_turn,
        resume_turn,
        compact,
    })
}
