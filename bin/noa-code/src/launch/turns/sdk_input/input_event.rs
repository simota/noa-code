use std::io::{self};
use std::ops::ControlFlow;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::{Observer, SessionConfig};
use noa_code_tools::Approval;

use crate::agent_profiles::MainAgentTools;
use crate::background_tasks::Tasks;
use crate::conversation::record_background_context;
use crate::launch::options::LaunchCli;
use crate::launch::turns::Flow;
use crate::mcp::Connections;
use crate::plugin_reload::{PluginReload, activate_pending_plugins};
use crate::print_input::Stream;
use crate::print_wait::PrintWait;
use crate::prompt_turn::{PromptTurn, channel_task, due_schedule};
use crate::providers::Api;
use crate::providers::Backend;
use crate::run_exit::{fail, finish_background_budget};
use crate::runtime::{Runtime, Terminal};
use crate::session_status::attached_session_status;
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::startup_input::background_rename;
use crate::{
    background_sessions, background_tasks, config_controls, context_view, goal, ide, import_config,
    mcp, model_controls, peer_messaging, print_input, print_output, providers, scheduled_tasks,
    settings, side_questions, tui, usage_view,
};

pub(super) struct InputEventContext<'a, 'b, F> {
    pub(super) api: &'a Api,
    pub(super) approve: Approval,
    pub(super) attached_side: &'a Option<side_questions::attached::Worker>,
    pub(super) background: &'a Tasks,
    pub(super) cli: &'a LaunchCli,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) directories: &'a DirectorySettings,
    pub(super) input_event: &'a mut Option<(Option<String>, serde_json::Value)>,
    pub(super) mcp_connections: &'a Connections,
    pub(super) model_controls: &'a mut model_controls::Controls<'b>,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) prepare_turn_init: &'a F,
    pub(super) print_wait: &'a PrintWait,
    pub(super) provider: Backend,
    pub(super) record_wakeups: bool,
    pub(super) runtime: &'a mut Runtime,
    pub(super) sdk_agent_tools: &'a mut MainAgentTools,
    pub(super) sdk_turn_init: bool,
    pub(super) session_config: &'a mut SessionConfig,
    pub(super) settings: &'a settings::Settings,
    pub(super) slash_commands: bool,
    pub(super) state: &'a mut ConversationState,
    pub(super) status: &'a mut ExitCode,
    pub(super) stream: &'a mut Stream,
    pub(super) task: &'a mut Option<tui::Task>,
    pub(super) terminal: &'a mut Terminal,
}

pub(super) async fn await_input_event<F>(context: InputEventContext<'_, '_, F>) -> ControlFlow<Flow>
where
    F: Fn(&mut Terminal, &Runtime, &SessionConfig, &model_controls::Controls<'_>, &providers::Api),
{
    let InputEventContext {
        api,
        approve,
        attached_side,
        background,
        cli,
        context_files,
        directories,
        input_event,
        mcp_connections,
        model_controls,
        plugin_reload,
        prepare_turn_init,
        print_wait,
        provider,
        record_wakeups,
        runtime,
        sdk_agent_tools,
        sdk_turn_init,
        session_config,
        settings,
        slash_commands,
        state,
        status,
        stream,
        task,
        terminal,
    } = context;
    if input_event.is_none() {
        let side_context = attached_side.as_ref().map(|side| {
            (
                side,
                side_questions::WorkingContext::new(&state.history.0, state.journal.compaction()),
                runtime.agent.system_prompt().into_owned(),
                session_config.clone(),
            )
        });
        let response_language_instruction = runtime.agent.response_language_instruction();
        let refresh_side_model = |model: &str, effort: &str| {
            let Some((side, messages, system, template)) = side_context.as_ref() else {
                return;
            };
            let mut config = template.clone();
            model.clone_into(&mut config.model);
            effort.clone_into(&mut config.effort);
            let (client, _) = model_controls.clients(provider, api, &config);
            side.configure(side_questions::attached::Context {
                messages: messages.clone(),
                system: system.clone(),
                response_language_instruction: response_language_instruction.clone(),
                retry: runtime.agent.retry,
                client: Arc::from(client),
                active_models: None,
            });
        };
        refresh_side_model(&session_config.model, &session_config.effort);
        let hold_running = settings.bg_tasks_report_running()
            && (background.has_live_agent_or_workflow_work() || runtime.workflows.has_live_runs());
        if let Err(error) = background_sessions::activity(
            cli.background_input.as_deref(),
            if hold_running { "busy" } else { "idle" },
        ) {
            return ControlFlow::Break(Flow::Exit(fail(&format!(
                "cannot record background session state: {error}"
            ))));
        }
        let recorder = state.journal.model_recorder();
        let (model, effort) = (&mut session_config.model, &mut session_config.effort);
        let before = model.clone();
        let before_effort = effort.clone();
        let before_thinking = model_controls.thinking();
        let before_fast = model_controls.fast_preference();
        let previous_stop = state.history.1.clone();
        let can_fire = scheduled_tasks::can_fire(state.history.1.as_ref());
        let goal_wakeup = cli.background_input.as_deref().zip(
            terminal
                .goal
                .idle_deadline()
                .filter(|_| can_fire && terminal.goal_idle_allowed(settings)),
        );
        if let Some(output) = terminal.structured_output.as_mut() {
            let next_state = if previous_stop
                .as_ref()
                .is_some_and(noa_code_agent::is_deferred)
            {
                print_output::SessionState::RequiresAction
            } else if hold_running {
                print_output::SessionState::Running
            } else {
                print_output::SessionState::Idle
            };
            output.emit_session_state(next_state);
        }
        let mut stdout = io::stdout();
        let next_input = stream.next_turn(&mut stdout, async |request| {
            if let Some(response) = background_rename(request, |name| {
                if !state.journal.is_saved() {
                    background_sessions::save_provisional_name(
                        cli.background_input.as_deref().expect("background input"),
                        name,
                    )?;
                }
                state.journal.rename(name)
            }) {
                return response;
            }
            if request["subtype"] == background_sessions::CANCEL_LOOP_WAKEUP {
                let cancelled = if record_wakeups {
                    background
                        .schedules()
                        .cancel_wakeup(Some(&mut state.journal))
                } else {
                    Ok(false)
                };
                return print_input::SessionResponse::LoopWakeup(
                    cancelled.map_err(|error| format!("Cannot cancel the pending wakeup: {error}")),
                );
            }
            if slash_commands && request["subtype"] == background_sessions::MODEL_PICKER {
                let choice = async {
                    let request = model_controls::ModelPickerRequest::parse(request)?;
                    model_controls
                        .attached_picker(request, (provider, model, effort), &recorder)
                        .await
                }
                .await;
                if choice.is_ok() {
                    refresh_side_model(model, effort);
                }
                return print_input::SessionResponse::ModelPicker(choice);
            }
            if slash_commands
                && let Some(response) = attached_session_status(
                    request,
                    (provider, model),
                    model_controls,
                    Some(api),
                    cli.background_input.as_deref(),
                    mcp_connections.peers.as_deref(),
                )
            {
                return response;
            }
            if print_input::settings_request_needs_model(request) {
                return print_input::SessionResponse::AppliedModel(Some(
                    model_controls.sdk_applied_model(provider, model, effort),
                ));
            }
            if request["subtype"] == "set_max_thinking_tokens" {
                let result = model_controls.select_sdk_thinking(request);
                if result == Ok(true) {
                    refresh_side_model(model, effort);
                }
                return print_input::SessionResponse::Ack(result.map(|_| ()));
            }
            if request["subtype"] == "get_context_usage" {
                let data = context_view::Snapshot::from_history(
                    &runtime.agent.system_prompt(),
                    context_view::available_specs(&runtime.agent.tools)
                        .chain(context_view::available_specs(&terminal.mcp_tools())),
                    &state.history.0,
                    state.journal.context(),
                );
                return data.query(
                    request,
                    model_controls.context_window(provider, model),
                    (provider, Some(api), model_controls.thinking()),
                );
            }
            let result = model_controls
                .select_sdk_model((provider, model, effort), request, Some(api), &recorder)
                .await;
            if result.is_ok() {
                refresh_side_model(model, effort);
            }
            print_input::SessionResponse::Model(result)
        });
        let exit_after_stop_delay = settings.exit_after_stop_delay();
        let idle_deadline = exit_after_stop_delay.map(|delay| tokio::time::Instant::now() + delay);
        let input = Box::pin(background
                .serve(approve, false, true, async {
                    tokio::select! {
                        biased;
                        input = next_input => Ok(Some(input)),
                        _ = background.wait_for_activity(previous_stop.as_ref()) => Ok(None),
                        _ = background.schedules().wait_ready(false), if can_fire => Ok(None),
                        _ = peer_messaging::wait_for_events(mcp_connections.peers.as_deref()), if can_fire => Ok(None),
                        result = background_sessions::wait_for_goal_attachment(goal_wakeup) => result.map(|()| None),
                        _ = async {
                            match idle_deadline {
                                Some(at) => tokio::time::sleep_until(at).await,
                                None => std::future::pending().await,
                            }
                        } => Ok(Some(Ok(None))),
                    }
                }))
                .await;
        if session_config.model != before
            || session_config.effort != before_effort
            || model_controls.fast_preference() != before_fast
            || provider == Backend::Anthropic && model_controls.thinking() != before_thinking
        {
            model_controls.use_session_model((provider, api), runtime, session_config);
            terminal
                .structured_output
                .as_mut()
                .expect("stream output")
                .set_model(&settings.request_model(provider, &session_config.model, false));
        }
        if let Some(agent) = stream.main_agent()
            && agent != session_config.agent
        {
            terminal.agent_tools =
                match sdk_agent_tools.apply(&mut runtime.agent.tools, agent.as_ref()) {
                    Ok(selection) => selection,
                    Err(error) => return ControlFlow::Break(Flow::Exit(fail(&error))),
                };
            if let Err(error) = background_sessions::record_main_agent(
                cli.background_input.as_deref(),
                agent.as_ref().map(|agent| agent.name.as_str()),
            ) {
                return ControlFlow::Break(Flow::Exit(fail(&format!(
                    "cannot record the background agent: {error}"
                ))));
            }
            session_config.agent = agent;
        }
        let mut scheduled = None;
        let input = match input {
            Ok(input) => input,
            Err(error) => {
                terminal.pause_goal_for_attachment(&error);
                return ControlFlow::Break(Flow::NextTurn);
            }
        };
        let input = match input {
            Some(Ok(Some(input))) => Some(input),
            Some(Ok(None)) => {
                match stream
                    .apply_reload(plugin_reload, !state.history.0.is_empty(), &mut stdout)
                    .await
                {
                    Ok(true) => return ControlFlow::Break(Flow::NextTurn),
                    Ok(false) => {}
                    Err(error) => return ControlFlow::Break(Flow::Exit(fail(&error.to_string()))),
                }
                if let Err(error) = runtime
                    .permissions
                    .record(session_config, &mut state.journal)
                {
                    return ControlFlow::Break(Flow::Exit(fail(&format!(
                        "cannot save the permission mode: {error}"
                    ))));
                }
                if stream.ending() {
                    terminal.finish_background().await;
                    return ControlFlow::Break(Flow::Exit(ExitCode::SUCCESS));
                }
                let ready = match Box::pin(print_wait.next_turn(terminal, state, approve)).await {
                    Ok(ready) => ready,
                    Err(error) => return ControlFlow::Break(Flow::Exit(fail(&error.to_string()))),
                };
                if background.spend().exhausted() {
                    return ControlFlow::Break(Flow::Exit(
                        finish_background_budget(terminal).await,
                    ));
                }
                if !ready {
                    terminal.finish_background().await;
                    return ControlFlow::Break(Flow::Exit(*status));
                }
                None
            }
            None => {
                activate_pending_plugins(plugin_reload, state, terminal).await;
                if let Err(error) = record_background_context(terminal, state) {
                    return ControlFlow::Break(Flow::Exit(fail(&error.to_string())));
                }
                if can_fire {
                    let channel = match channel_task(false, terminal, state).await {
                        Ok(turn) => turn,
                        Err(error) => {
                            return ControlFlow::Break(Flow::Exit(fail(&format!(
                                "cannot record peer notices: {error}"
                            ))));
                        }
                    };
                    scheduled = channel.and_then(PromptTurn::task).or_else(|| {
                        due_schedule(
                            background,
                            context_files,
                            false,
                            directories.has_prompt_hooks() || stream.hooks().has_prompt(),
                        )
                    });
                }
                if scheduled.is_none() && !background.can_wake(previous_stop.as_ref()) {
                    let now = std::time::Instant::now();
                    if let Some((input, _)) = goal_wakeup.filter(|(_, deadline)| *deadline <= now)
                        && terminal.goal_idle_allowed(settings)
                    {
                        match background_sessions::has_attachment(input) {
                            Ok(true) => {
                                if let Some(notice) =
                                    terminal.goal.queue_idle_wakeup(now, background)
                                {
                                    terminal.on_tool_notice(notice);
                                }
                            }
                            Ok(false) => {}
                            Err(error) => terminal.pause_goal_for_attachment(&error),
                        }
                    }
                    if !terminal.goal.wakeup_pending() {
                        return ControlFlow::Break(Flow::NextTurn);
                    }
                }
                None
            }
            Some(Err(error)) => return ControlFlow::Break(Flow::Exit(fail(&error.to_string()))),
        };
        let Some(input) = input else {
            *task = scheduled;
            if sdk_turn_init {
                prepare_turn_init(terminal, runtime, session_config, model_controls, api);
            }
            terminal
                .structured_output
                .as_mut()
                .expect("stream output")
                .begin_background_turn();
            if let Err(error) =
                background_sessions::activity(cli.background_input.as_deref(), "busy")
            {
                return ControlFlow::Break(Flow::Exit(fail(&format!(
                    "cannot record background session state: {error}"
                ))));
            }
            return ControlFlow::Break(Flow::Proceed(()));
        };
        if let Err(error) = background_sessions::activity(cli.background_input.as_deref(), "busy") {
            return ControlFlow::Break(Flow::Exit(fail(&format!(
                "cannot record background session state: {error}"
            ))));
        }
        activate_pending_plugins(plugin_reload, state, terminal).await;
        let (mut next, event) = input.into_task();
        if next.bound_command.is_none()
            && !directories.has_prompt_hooks()
            && !stream.hooks().has_prompt()
            && (!slash_commands
                || (model_controls::Command::parse(&next.text).is_none()
                    && background_tasks::Command::parse(&next.text).is_none()
                    && config_controls::command(&next.text).is_none()
                    && usage_view::command(&next.text).is_none()
                    && goal::command(&next.text).is_none()
                    && tui::color_command(&next.text).is_none()
                    && !plugin_reload.local_doctor(&next.text)
                    && !import_config::is_command(&next.text)
                    && mcp::SlashCommand::parse(&next.text).is_none()
                    && !ide::command(&next.text)))
            && let Err(error) = next.apply_project_skill(context_files)
        {
            return ControlFlow::Break(Flow::Exit(fail(&format!("cannot load skill: {error}"))));
        }
        *task = Some(next);
        *input_event = Some(event);
    }
    ControlFlow::Continue(())
}
