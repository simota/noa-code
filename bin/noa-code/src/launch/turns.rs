use std::io::{self, IsTerminal};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::{MessageLog, SessionConfig};
use noa_code_core::StopReason;
use noa_code_noa::TerminalTab;
use noa_code_tools::hooks::with_shell_directory;

use crate::conversation::ForkSource;
use crate::prompt_loop::update_tab_title;
use crate::providers::Backend;
use crate::run_exit::{fail, finish_budget};
use crate::runtime::{Runtime, Terminal};
use crate::session_start::Execution;
use crate::session_status::{attached_session_status, status_metadata};
use crate::startup_input::{background_name_recorder, background_rename};
use crate::{
    agent_profiles, background_sessions, model_controls, print_input, providers, sdk_hooks,
    settings, side_questions, tui,
};

mod next_turn;
mod sdk_input;
mod tool_hooks;
mod turn_context;
mod turn_hooks;
mod turn_loop;
mod turn_outcome;
mod turn_start;
mod turn_work;

pub(super) use turn_loop::TurnLoop;

use super::arguments::LaunchOptions;

pub(super) enum Flow<T = ()> {
    Proceed(T),
    NextTurn,
    Exit(ExitCode),
}

pub(super) async fn run_turns<F, W>(turn_loop: TurnLoop<'_, F, W>) -> ExitCode
where
    F: Fn(&mut Terminal, &Runtime, &SessionConfig, &model_controls::Controls<'_>, &providers::Api),
{
    let TurnLoop {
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
        mut save_next,
        mut first_session_id,
        mut pending_handoff,
        cwd,
        settings,
        record_wakeups,
        launch_directories,
        permissions,
        permission_rules,
        diff_workspace,
        skip_deferred_on_resume,
        plugins,
        agent_catalog,
        mut task,
        bypass_available,
        _attached_peer_reviews,
        mut after_initial_message,
        mut resume_paused_turn,
        mut automatic_resume,
        mcp_dialog,
        permission_notifications,
        notification_channel,
        mcp_connections,
        _mcp_startup,
        ide_session,
        directories,
        styles,
        context_files,
        plugin_reload,
        background_shell,
        mcp_restore,
        mcp_tasks,
        mcp_background,
        local_questions,
        tool_background_key,
        can_delegate,
        shell_tool,
        mut config_controls,
        mut model_controls,
        mut carried_turn_fast,
        mut resume_hook_start,
        mut input_event,
        mut carried_agents,
        mut carried_shells,
        sdk_turn_init,
        _config_changes,
        prompt_checks,
        tab,
        mut terminal,
        print_wait,
        terminal_can_suggest,
        mut composer,
        mut routed_prompt_check,
        respond_to_bash_commands,
        api,
        provider,
        subagent_followups,
        save_subagents,
        mut sdk_agent_tools,
        mut session_config,
        end_conversation,
        mut state,
        mut runtime,
        mut status,
        mut pending_findings,
        mut side_thread,
        _attached_preview,
        _attached_diff,
        attached_side,
        mut previous,
        mut pending_session_start,
        mut pending_clear,
        prepare_turn_init,
        mut schedule_plugin_update,
        mut plugin_updates,
    } = turn_loop;
    let LaunchOptions {
        automatic_storage,
        bare,
        deny_unanswered_permissions,
        format,
        permission_host,
        print,
        restricted,
        safe_mode,
        streamed_input,
        suggest_prompt,
        interactive,
        explorer,
        review_provider,
        slash_commands,
        interactive_terminal,
        rich,
        approve,
        ..
    } = *options;
    'turns: loop {
        let turn_start::TurnStart {
            installing_carried_agents,
            resuming_interrupted_turn,
            resuming_paused_turn,
            mut resume_turn,
            compact,
        } = match turn_start::begin_turn(turn_start::TurnStartContext {
            api: &api,
            approve,
            attached_side: &attached_side,
            automatic_resume: &mut automatic_resume,
            automatic_storage,
            background,
            carried_agents: &carried_agents,
            cli: &cli,
            composer: &mut composer,
            config_controls: &mut config_controls,
            context_files,
            cwd,
            diff_workspace: &diff_workspace,
            directories,
            end_conversation: &end_conversation,
            explorer,
            first_session_id: &mut first_session_id,
            ide_session,
            input_event: &mut input_event,
            interactive,
            interactive_terminal,
            mcp_connections,
            model_controls: &mut model_controls,
            pending_clear: &mut pending_clear,
            pending_handoff: &mut pending_handoff,
            pending_session_start: &mut pending_session_start,
            permission_rules,
            plugin_reload,
            plugins: &plugins,
            prepare_turn_init: &prepare_turn_init,
            pricing: &pricing,
            print,
            print_wait: &print_wait,
            provider,
            record_wakeups,
            resume_hook_start: &mut resume_hook_start,
            resume_paused_turn: &mut resume_paused_turn,
            runtime: &mut runtime,
            save_next: &mut save_next,
            save_subagents,
            sdk_agent_tools: &mut sdk_agent_tools,
            sdk_turn_init,
            session_config: &mut session_config,
            settings,
            skip_deferred_on_resume,
            slash_commands,
            state: &mut state,
            status: &mut status,
            store: &store,
            stream,
            streamed_input,
            styles,
            subagent_followups: &subagent_followups,
            tab: &tab,
            task: &mut task,
            terminal: &mut terminal,
            tool_selection: &tool_selection,
        })
        .await
        {
            Flow::Proceed(value) => value,
            Flow::NextTurn => continue 'turns,
            Flow::Exit(code) => return code,
        };
        let turn_context::TurnContext {
            handoff,
            interrupt,
            already_full,
            goal_turn,
            interactive_suggestions,
            suggestion_preference,
            pre_tokens,
            response_line,
            transcript,
            side_context,
        } = match turn_context::prepare_turn_context(turn_context::TurnContextContext {
            api: &api,
            attached_side: &attached_side,
            background,
            cli: &cli,
            compact: &compact,
            composer: &composer,
            interactive_terminal,
            model_controls: &model_controls,
            pending_handoff: &mut pending_handoff,
            permission_rules,
            provider,
            runtime: &mut runtime,
            session_config: &session_config,
            settings,
            slash_commands,
            state: &state,
            streamed_input,
            suggest_prompt,
            task: &task,
            terminal: &mut terminal,
            terminal_can_suggest,
        }) {
            Ok(value) => value,
            Err(code) => return code,
        };
        let side = side_context.filter(|_| composer.is_some()).map(|context| {
            let launch: Option<side_questions::ForkLauncher<'_>> =
                runtime.forks.enabled().then(|| {
                    let source = ForkSource {
                        runtime: &runtime,
                        config: &session_config,
                        model_controls: &model_controls,
                        provider,
                        api: &api,
                        mcp: mcp_connections,
                        directories,
                        background,
                        rules: permission_rules,
                        transcript: state.journal.path().map(Path::to_owned),
                        read_state: terminal.file_read_state.clone(),
                        usage: state.journal.usage_recorder(),
                        auto_compaction: config_controls.auto_compaction_enabled(),
                    };
                    let mcp_tools: Vec<_> = terminal
                        .mcp_tools()
                        .into_iter()
                        .map(noa_code_agent::SharedTool::from)
                        .collect();
                    let followups = &subagent_followups;
                    let launch: side_questions::ForkLauncher<'_> =
                        Box::new(move |history, prompt| {
                            let policy = source
                                .runtime
                                .skill_runner
                                .as_ref()
                                .map(agent_profiles::SkillRunner::fork_policy);
                            let tools = mcp_tools
                                .iter()
                                .cloned()
                                .map(|tool| Box::new(tool) as Box<dyn noa_code_core::Tool>);
                            let fork = source.build(history, None, tools, approve, policy)?;
                            source
                                .runtime
                                .forks
                                .launch(fork, prompt, source.background, followups)
                        });
                    launch
                });
            side_questions::Work::new(&runtime.agent, context, &mut side_thread.main, launch)
        });
        let keep_background = terminal.live_background
            || mcp_tasks == noa_code_tools::mcp::TaskMode::Background
            || print && background_shell;
        let sdk_model = stream.as_ref().map(|_| {
            (
                session_config.clone(),
                background_name_recorder(&state.journal, cli.background_input.as_deref()),
            )
        });
        let thinking_at_turn_start = model_controls.thinking();
        let fast_at_turn_start = model_controls.fast_preference();
        let resumed_fast = if resuming_paused_turn {
            carried_turn_fast.take()
        } else {
            None
        };
        model_controls.begin_fast_mode_turn(provider, &session_config.model, resumed_fast);
        let ultrathink_enabled = settings.ultrathink_enabled();
        let continuing_turn = task.is_none()
            && (resuming_interrupted_turn
                || resuming_paused_turn
                || state.history.1 == Some(StopReason::Continue)
                    && state.journal.paused_turn_requests().is_some()
                || state
                    .history
                    .1
                    .as_ref()
                    .is_some_and(noa_code_agent::is_deferred));
        let turn_effort = if continuing_turn {
            state.journal.turn_effort().and_then(|value| {
                settings::EFFORTS
                    .into_iter()
                    .chain(["auto"])
                    .find(|level| *level == value)
            })
        } else if ultrathink_enabled
            && interactive_terminal
            && !print
            && task.as_ref().is_some_and(tui::Task::terminal_ultrathink)
        {
            model_controls.ultrathink_effort(provider, &session_config)
        } else {
            None
        };
        let mut working_model = model_controls::Working::new(
            &model_controls,
            (provider, &api),
            &session_config,
            &state.journal,
            (
                terminal.request_models.clone(),
                terminal.queued_request_models.clone(),
            ),
            terminal.model_cache.clone(),
        )
        .with_turn_effort(turn_effort);
        let resumed_turn_model = state.journal.turn_model().filter(|_| continuing_turn);
        working_model.use_skill_model(resumed_turn_model);
        if resumed_turn_model.is_some()
            && let Some(effort) = turn_effort
        {
            working_model.apply_skill_effort(effort);
        }
        let turn_model = working_model.clone();
        let background_model_controls = cli.background_input.is_some() && slash_commands;
        if let Some(stream) = stream.as_mut() {
            stream.bind_usage_report(
                cli.background_id.as_deref().filter(|_| slash_commands),
                (&session_config.provider, Some(&api)),
                Some(&state.journal),
                &pricing,
                settings.prompt_cache_ttl(),
            );
        }
        if turn_effort.is_none()
            && resumed_turn_model.is_none()
            && resumed_fast.is_some_and(|mode| mode != fast_at_turn_start)
        {
            let (client, fallback) = model_controls.clients_for_turn(
                provider,
                &api,
                &session_config,
                None,
                model_controls.running_fast_preference(),
            );
            *terminal
                .request_models
                .write()
                .expect("resumed request model") = Some(Arc::new(noa_code_agent::RequestModels {
                client,
                fallback,
                model_version: 0,
            }));
        }
        let tool_hooks::ToolHooks {
            live_context,
            prompt_hooks,
            ide_review,
            subagent_output,
        } = match tool_hooks::install_tool_hooks(tool_hooks::ToolHooksContext {
            agent_catalog,
            api: &api,
            approve,
            bypass_available,
            can_delegate,
            cli: &cli,
            compact: &compact,
            composer: &mut composer,
            config_controls: &config_controls,
            context_files,
            cwd,
            deny_unanswered_permissions,
            directories,
            ide_session,
            interactive_terminal,
            local_questions,
            mcp_connections,
            mcp_permission_prompt: &mcp_permission_prompt,
            permission_host,
            permission_rules,
            permissions,
            plugin_reload,
            print,
            provider,
            runtime: &runtime,
            session_config: &session_config,
            settings,
            slash_commands,
            state: &state,
            stream,
            terminal: &mut terminal,
            tool_selection: &tool_selection,
        }) {
            Ok(value) => value,
            Err(code) => return code,
        };
        let turn_hooks::TurnHooks {
            tool_hooks,
            skill_efforts,
            skill_shell_runtime,
            shell,
            turn_pause,
        } = match turn_hooks::prepare_turn_hooks(turn_hooks::TurnHooksContext {
            background,
            carried_agents: &mut carried_agents,
            carried_shells: &mut carried_shells,
            compact: &compact,
            composer: &mut composer,
            context_files,
            cwd,
            directories,
            goal_turn,
            ide_review,
            ide_session,
            installing_carried_agents,
            runtime: &runtime,
            session_config: &session_config,
            settings,
            shell_tool: &shell_tool,
            slash_commands,
            state: &state,
            stream,
            subagent_output,
            task: &task,
            terminal: &mut terminal,
            tool_background_key: &tool_background_key,
            ultrathink_enabled,
        }) {
            Flow::Proceed(value) => value,
            Flow::NextTurn => continue 'turns,
            Flow::Exit(code) => return code,
        };
        let hook_prompt = match task.as_mut() {
            Some(task) => {
                let user_prompt = task.is_user_prompt();
                match task.hook_prompt_id() {
                    Ok(id) => Some(directories.begin_hook_prompt(id, user_prompt)),
                    Err(error) => return fail(&error.to_string()),
                }
            }
            None => None,
        };
        if let Some(composer) = &mut composer {
            composer.set_goal_started_at(terminal.goal_started_at(settings));
            if let Err(error) = composer.set_status_metadata(status_metadata(
                &model_controls,
                (provider, &session_config),
                directories,
                (cwd, plugin_reload.styles.active_name()),
                background.spend().pricing(),
                &api,
            )) {
                return fail(&error.to_string());
            }
            terminal.working_status =
                composer.prepare_working_status(&state, terminal.latest_usage());
        }
        let mut plain_input =
            (composer.is_none() && stream.is_none() && !print && tui::plain::Composer::available())
                .then(|| std::mem::take(&mut terminal.plain));
        let turn_started = std::time::Instant::now();
        let work = turn_work::run_turn_work(turn_work::TurnWorkContext {
            api: &api,
            background,
            bare,
            cli: &cli,
            compact: &compact,
            context_files,
            cwd,
            directories,
            explorer,
            handoff: &handoff,
            interactive,
            interactive_terminal,
            interrupt: &interrupt,
            launch_directories: &launch_directories,
            mcp_background: &mcp_background,
            mcp_connections,
            mcp_dialog,
            notification_channel,
            permission_host,
            permission_rules,
            plugin_reload,
            plugin_updates: &mut plugin_updates,
            pre_tokens,
            print,
            prompt_checks: &prompt_checks,
            prompt_hooks: &prompt_hooks,
            provider,
            recording,
            restricted,
            resume_turn: &mut resume_turn,
            resuming_interrupted_turn,
            routed_prompt_check: &mut routed_prompt_check,
            runtime: &runtime,
            safe_mode,
            schedule_plugin_update: &mut schedule_plugin_update,
            session_config: &session_config,
            settings,
            shell_tool: &shell_tool,
            slash_commands,
            state: &mut state,
            streamed_input,
            task: &mut task,
            terminal: &mut terminal,
            turn_model: &turn_model,
            ultrathink_enabled,
        });
        let work = background.serve(
            approve,
            !print && io::stdin().is_terminal() && io::stderr().is_terminal(),
            keep_background,
            with_shell_directory(
                Some(shell),
                Box::pin(sdk_hooks::with_tool_hooks(
                    tool_hooks,
                    Box::pin(noa_code_tools::with_skill_shell_runtime(
                        skill_shell_runtime,
                        work,
                    )),
                )),
            ),
        );
        let work = Box::pin(tui::while_working_with_side(
            composer.as_mut(),
            Some(&response_line),
            tui::permission_notifications::with_foreground(
                permission_notifications.clone(),
                rich,
                turn_model.with_skill_efforts(skill_efforts, work),
            ),
            side,
            Some(&mut working_model),
            transcript.as_ref(),
            tool_background_key.as_ref(),
        ));
        let result = if let Some(stream) = stream.as_mut() {
            let token = interrupt
                .as_ref()
                .expect("stream interruption token")
                .token();
            let (mut selected, rename) = sdk_model.expect("stream model selection");
            let context = live_context.expect("stream context usage");
            let before_thinking = model_controls.thinking();
            let mut attached_model = turn_model.clone();
            let result = stream
                .while_running(
                    work,
                    token,
                    &mut io::stdout(),
                    Some((plugin_reload, true)),
                    background_model_controls,
                    async |request| {
                        if let Some(response) = background_rename(request, &rename) {
                            return response;
                        }
                        if let Some(
                            kind @ (background_sessions::MODEL_CONTROL
                            | background_sessions::MODEL_PICKER),
                        ) = request["subtype"].as_str()
                        {
                            let response = if kind == background_sessions::MODEL_PICKER {
                                print_input::SessionResponse::ModelPicker(
                                    match model_controls::ModelPickerRequest::parse(request) {
                                        Ok(request) => {
                                            attached_model.attached_picker(request).await
                                        }
                                        Err(error) => Err(error),
                                    },
                                )
                            } else {
                                let command = request["command"]
                                    .as_str()
                                    .and_then(model_controls::Command::parse)
                                    .expect("typed attached model command");
                                let message = attached_model
                                    .attached_command(command)
                                    .await
                                    .unwrap_or_else(|error| error.to_string());
                                print_input::SessionResponse::AttachedModelNotice(message)
                            };
                            (selected.model, selected.effort) = attached_model.selection();
                            return response;
                        }
                        if slash_commands
                            && let Some(response) = attached_session_status(
                                request,
                                (provider, &selected.model),
                                &model_controls,
                                Some(&api),
                                cli.background_input.as_deref(),
                                mcp_connections.peers.as_deref(),
                            )
                        {
                            return response;
                        }
                        if print_input::settings_request_needs_model(request) {
                            return print_input::SessionResponse::AppliedModel(Some(
                                model_controls.sdk_applied_model(
                                    provider,
                                    &selected.model,
                                    &selected.effort,
                                ),
                            ));
                        }
                        if request["subtype"] == "get_context_usage" {
                            let data = context.read().expect("SDK context");
                            return data.query(
                                request,
                                model_controls.context_window(provider, &selected.model),
                                (provider, Some(&api), model_controls.thinking()),
                            );
                        }
                        let (response, changed) = if request["subtype"] == "set_max_thinking_tokens"
                        {
                            let result = model_controls.select_sdk_thinking(request);
                            let changed =
                                provider == Backend::Anthropic && result.as_ref() == Ok(&true);
                            (
                                print_input::SessionResponse::Ack(result.map(|_| ())),
                                changed,
                            )
                        } else {
                            let before = selected.model.clone();
                            let before_effort = selected.effort.clone();
                            let result = model_controls
                                .select_sdk_model(
                                    (provider, &mut selected.model, &mut selected.effort),
                                    request,
                                    Some(&api),
                                    |model, effort| {
                                        attached_model.record_sdk_selection(model, effort)
                                    },
                                )
                                .await;
                            let changed =
                                selected.model != before || selected.effort != before_effort;
                            if changed {
                                model_controls.update_subagent_model(&selected);
                            }
                            (print_input::SessionResponse::Model(result), changed)
                        };
                        if changed {
                            attached_model.use_sdk_selection(&selected.model, &selected.effort);
                        }
                        response
                    },
                )
                .await;
            if let Some(model) = terminal.refusal_model.take() {
                if let Err(error) = attached_model.switch_after_refusal(&model) {
                    eprintln!("Cannot record model selection: {error}");
                }
                selected.model = model;
            }
            attached_model.finish();
            if selected.model != session_config.model
                || selected.effort != session_config.effort
                || model_controls.fast_preference() != fast_at_turn_start
                || provider == Backend::Anthropic && model_controls.thinking() != before_thinking
            {
                session_config.model = selected.model;
                session_config.effort = selected.effort;
                model_controls.use_session_model((provider, &api), &mut runtime, &session_config);
                if let Some(output) = &mut terminal.structured_output {
                    output.set_model(&settings.request_model(
                        provider,
                        &session_config.model,
                        false,
                    ));
                }
            }
            result
        } else {
            let result = if let Some(input) = &mut plain_input {
                input
                    .while_working(slash_commands, ide_session.as_ref(), work)
                    .await
                    .flatten()
            } else {
                work.await
            };
            if let Some(model) = terminal.refusal_model.take()
                && let Err(error) = working_model.switch_after_refusal(&model)
            {
                eprintln!("Cannot record model selection: {error}");
            }
            let selected = working_model.finish();
            if selected.model != session_config.model
                || selected.effort != session_config.effort
                || model_controls.thinking() != thinking_at_turn_start
                || model_controls.fast_preference() != fast_at_turn_start
            {
                session_config.model = selected.model;
                session_config.effort = selected.effort;
                model_controls.use_session_model((provider, &api), &mut runtime, &session_config);
            }
            result
        };
        if let Some(input) = plain_input {
            terminal.plain = input;
        }
        drop(hook_prompt);
        if let Err(error) = terminal.clear_running_goal(Some(&mut state.journal)) {
            return fail(&format!("cannot clear the goal: {error}"));
        }
        let result = match result {
            Ok(result) => result,
            Err(error) => return fail(&error.to_string()),
        };
        if let Some(mut title) = terminal.session_title.take()
            && matches!(&result, Execution::Task(Ok(_)))
        {
            match title.finish().await.and_then(|title| {
                title
                    .as_deref()
                    .map_or(Ok(false), |title| state.journal.set_generated_title(title))
            }) {
                Ok(true) if tab.is_some() => update_tab_title(&state, settings, None),
                Ok(_) => (),
                Err(error) => eprintln!("Cannot save session title: {error}"),
            }
        }
        if matches!(&result, Execution::Task(_))
            && state.journal.is_saved()
            && let Err(error) = state.record_git_branch(cwd)
        {
            return fail(&format!("cannot save the Git branch: {error}"));
        }
        drop(interrupt);
        terminal.turn_pause = None;
        terminal.pending_inputs = None;
        terminal.worker_turn_queue = None;
        if let Some(composer) = &mut composer {
            composer.turn_pause = None;
            composer.goal_turn = None;
        }
        terminal.emit_background_events();
        terminal.side_context = None;
        terminal.working_status = None;
        terminal.live_context = None;
        terminal.tool_hooks = None;
        terminal.compaction_hooks = None;
        if let Err(error) = state
            .journal
            .set_task_list_expanded(background.checklist().expanded())
        {
            return fail(&format!("cannot save the task list display: {error}"));
        }
        let scheduled_tasks = background.schedules().snapshot(record_wakeups);
        let scheduled_turn = !scheduled_tasks.is_empty()
            || task.as_ref().is_some_and(|task| task.scheduled.is_some());
        if let Err(error) = state.journal.record_scheduled_tasks(scheduled_tasks) {
            return fail(&format!("cannot save scheduled tasks: {error}"));
        }
        if let Err(error) = runtime
            .permissions
            .record(&mut session_config, &mut state.journal)
        {
            return fail(&format!("cannot save the permission mode: {error}"));
        }
        if stream.as_ref().is_some_and(print_input::Stream::ending) {
            terminal.finish_background().await;
            return ExitCode::SUCCESS;
        }
        if background.spend().exhausted() && !matches!(&result, Execution::Task(_)) {
            return finish_budget(&mut terminal).await;
        }
        let mut background_turn_ready = false;
        let mut completed_turn = false;
        let mut response_finished = None;
        let mut recap_finished = None;
        let mut background_result = None;
        let mut paused_for_background = false;
        if tab.is_some() {
            TerminalTab::set_background_progress(background.has_running_agents());
            TerminalTab::set_working_progress(false);
        }
        let outcome = turn_outcome::handle_turn_outcome(turn_outcome::TurnOutcomeContext {
            after_initial_message: &after_initial_message,
            already_full,
            api: &api,
            approve,
            background,
            background_result: &mut background_result,
            background_turn_ready: &mut background_turn_ready,
            cli: &cli,
            completed_turn: &mut completed_turn,
            composer: &mut composer,
            cwd,
            format,
            handoff,
            interactive_suggestions,
            interactive_terminal,
            mcp_dialog,
            paused_for_background: &mut paused_for_background,
            pending_handoff: &mut pending_handoff,
            permission_rules,
            print,
            print_wait: &print_wait,
            recap_finished: &mut recap_finished,
            response_finished: &mut response_finished,
            result,
            settings,
            state: &mut state,
            status: &mut status,
            stream,
            suggestion_preference,
            task: &task,
            terminal: &mut terminal,
            turn_pause: &turn_pause,
            turn_started,
        })
        .await;
        terminal.transcript = None;
        match outcome {
            Flow::Proceed(()) => {}
            Flow::NextTurn => continue 'turns,
            Flow::Exit(code) => return code,
        }
        match next_turn::finish_turn(next_turn::NextTurnContext {
            after_initial_message: &mut after_initial_message,
            api: &api,
            approve,
            automatic_storage,
            background,
            background_result,
            background_shell,
            background_turn_ready,
            cli: &cli,
            completed_turn,
            composer: &mut composer,
            config_controls: &mut config_controls,
            context_files,
            custom_worktree,
            cwd,
            directories,
            first_session_id: &mut first_session_id,
            foreground_destination,
            format,
            interactive,
            mcp_connections,
            mcp_restore,
            model_controls: &mut model_controls,
            notification_channel,
            paused_for_background,
            pending_findings: &mut pending_findings,
            pending_handoff: &mut pending_handoff,
            permission_rules,
            plugin_reload,
            previous: &mut previous,
            print,
            print_wait: &print_wait,
            provider,
            recap_finished,
            respond_to_bash_commands,
            response_finished,
            resume_options: &resume_options,
            review_model: &review_model,
            review_provider,
            rich,
            runtime: &mut runtime,
            save_next: &mut save_next,
            scheduled_turn,
            session_config: &mut session_config,
            session_end,
            shell_tool: &shell_tool,
            side_thread: &mut side_thread,
            slash_commands,
            state: &mut state,
            status,
            streamed_input,
            subagent_followups: &subagent_followups,
            task: &mut task,
            terminal: &mut terminal,
        })
        .await
        {
            Flow::Proceed(()) => {}
            Flow::NextTurn => continue 'turns,
            Flow::Exit(code) => return code,
        }
    }
}
