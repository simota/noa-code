use std::io::{self};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use noa_code_agent::{CONVERSATION_CLOSED, Observer, is_conversation_ended};
use noa_code_core::StopReason;
use noa_code_tools::Approval;

use super::super::options::LaunchCli;
use super::Flow;
use crate::background_tasks::Tasks;
use crate::compaction_report::finish_compaction;
use crate::print_notices::{write_local_notice, write_print_report, write_print_text};
use crate::print_wait::PrintWait;
use crate::providers::Api;
use crate::run_exit::{
    fail, fail_run, finish_budget, finish_report, finish_report_with, publish_report,
};
use crate::runtime::Terminal;
use crate::session_start::Execution;
use crate::sessions::ConversationState;
use crate::tui::Task;
use crate::{
    print_input, print_output, prompt_suggestions, providers, sdk_hooks, settings, tui, wall_clock,
};

pub(super) struct TurnOutcomeContext<'a> {
    pub(super) after_initial_message: &'a Option<Task>,
    pub(super) already_full: bool,
    pub(super) api: &'a Api,
    pub(super) approve: Approval,
    pub(super) background: &'a Tasks,
    pub(super) background_result: &'a mut Option<(bool, bool)>,
    pub(super) background_turn_ready: &'a mut bool,
    pub(super) cli: &'a LaunchCli,
    pub(super) completed_turn: &'a mut bool,
    pub(super) composer: &'a mut Option<tui::Composer>,
    pub(super) cwd: &'a PathBuf,
    pub(super) format: print_output::Format,
    pub(super) handoff: Option<String>,
    pub(super) interactive_suggestions: bool,
    pub(super) interactive_terminal: bool,
    pub(super) mcp_dialog: Option<bool>,
    pub(super) paused_for_background: &'a mut bool,
    pub(super) pending_handoff: &'a mut Option<String>,
    pub(super) permission_rules: &'a Arc<noa_code_tools::PermissionRules>,
    pub(super) print: bool,
    pub(super) print_wait: &'a PrintWait,
    pub(super) recap_finished: &'a mut Option<std::time::Instant>,
    pub(super) response_finished: &'a mut Option<std::time::Instant>,
    pub(super) result: Execution,
    pub(super) settings: &'a settings::Settings,
    pub(super) state: &'a mut ConversationState,
    pub(super) status: &'a mut ExitCode,
    pub(super) stream: &'a mut Option<print_input::Stream>,
    pub(super) suggestion_preference: Option<bool>,
    pub(super) task: &'a Option<tui::Task>,
    pub(super) terminal: &'a mut Terminal,
    pub(super) turn_pause: &'a Option<noa_code_agent::Interrupt>,
    pub(super) turn_started: Instant,
}

pub(super) async fn handle_turn_outcome(context: TurnOutcomeContext<'_>) -> Flow {
    let TurnOutcomeContext {
        after_initial_message,
        already_full,
        api,
        approve,
        background,
        background_result,
        background_turn_ready,
        cli,
        completed_turn,
        mut composer,
        cwd,
        format,
        handoff,
        interactive_suggestions,
        interactive_terminal,
        mcp_dialog,
        paused_for_background,
        pending_handoff,
        permission_rules,
        print,
        print_wait,
        recap_finished,
        response_finished,
        result,
        settings,
        state,
        status,
        stream,
        suggestion_preference,
        task,
        terminal,
        turn_pause,
        turn_started,
    } = context;
    match result {
        Execution::SkillShellFailed(failure) => {
            *pending_handoff = handoff;
            let more_prompts = after_initial_message.is_some();
            if !more_prompts || format == print_output::Format::StreamJson {
                let written = match terminal.structured_output.as_mut() {
                    Some(output) => output.skill_shell_failure(&failure),
                    None => write_print_text(&failure.report),
                };
                if let Err(error) = written {
                    return Flow::Exit(fail(&format!("cannot write the result: {error}")));
                }
            }
            *status = if more_prompts {
                ExitCode::SUCCESS
            } else {
                finish_report(
                    &StopReason::EndTurn,
                    &failure.report,
                    &mut terminal.reporter,
                )
            };
            *background_result = (!more_prompts).then_some((true, false));
            terminal.finish_turn(
                &StopReason::EndTurn,
                *status == ExitCode::SUCCESS,
                &failure.report,
                None,
            );
        }
        Execution::PromptHook(stopped, events) => {
            if !stopped.interrupted
                && let Some(notice) = terminal.goal.paused_by_hook()
            {
                terminal.on_tool_notice(notice);
            }
            if !stopped.keep_prompt {
                *pending_handoff = handoff;
            }
            let stop = if stopped.interrupted {
                if let Some(prompt) = &task {
                    if let Some(composer) = &mut composer {
                        composer.restore_interrupted_prompt(prompt);
                    } else {
                        terminal.plain.restore_interrupted_prompt(prompt);
                    }
                }
                StopReason::Interrupted
            } else {
                StopReason::EndTurn
            };
            for event in events {
                terminal.on_tool_notice(event);
            }
            let result = if stopped.interrupted {
                write_print_report(terminal.structured_output.as_mut(), &stop, &stopped.report)
            } else if print || terminal.structured_output.is_some() {
                write_local_notice(terminal.structured_output.as_mut(), &stopped.report)
            } else {
                Ok(())
            };
            if let Err(error) = result {
                return Flow::Exit(fail(&format!("cannot write the result: {error}")));
            }
            let rich = terminal.is_rich();
            *status = finish_report_with(&stop, &stopped.report, &mut terminal.reporter, rich);
            terminal.finish_turn(&stop, *status == ExitCode::SUCCESS, &stopped.report, None);
        }
        Execution::Compaction(result) => {
            *status = match result.and_then(|report| finish_compaction(report, terminal, print)) {
                Ok(status) => status,
                Err(error) => {
                    return Flow::Exit(fail(&format!("cannot finish compaction: {error}")));
                }
            };
        }
        Execution::Task(result) => {
            let turn = match result {
                Ok(turn) => turn,
                Err(error) => return Flow::Exit(fail_run(terminal, &error.to_string())),
            };
            let mut outcome = match state.finish(turn, already_full) {
                Ok(outcome) => outcome,
                Err(e) => {
                    return Flow::Exit(fail(&format!("cannot record the end of the turn: {e}")));
                }
            };
            if let Some(peers) = terminal.mcp.as_ref().and_then(|mcp| mcp.peers.as_deref()) {
                peers.record_turn_result(&outcome.stop, &outcome.final_text);
            }
            match terminal
                .goal
                .finish(&mut state.journal, state.history.0.len(), &outcome.stop)
            {
                Ok(Some(notice)) => terminal.on_tool_notice(notice),
                Ok(None) => {}
                Err(error) => {
                    return Flow::Exit(fail(&format!("cannot record goal status: {error}")));
                }
            }
            terminal.publish_goal(settings);
            let displayed_api_error = terminal.display_report(&mut outcome);
            *completed_turn = outcome.stop == StopReason::EndTurn;
            *paused_for_background = outcome.stop == StopReason::Continue
                && turn_pause
                    .as_ref()
                    .is_some_and(noa_code_agent::Interrupt::requested);
            if is_conversation_ended(&outcome.stop) {
                terminal.finish_background().await;
                drop(terminal.take_idle_request());
                println!("{CONVERSATION_CLOSED}");
            }
            if background.spend().exhausted() {
                return Flow::Exit(finish_budget(terminal).await);
            }
            if noa_code_agent::is_deferred(&outcome.stop)
                && state
                    .history
                    .0
                    .last()
                    .is_some_and(|message| message.role == noa_code_core::Role::User)
            {
                state.history.1 = None;
            }
            let structured_answer = terminal.structured_answer.take();
            let more_prompts =
                after_initial_message.is_some() && outcome.stop == StopReason::EndTurn;
            if print
                && format == print_output::Format::Json
                && !more_prompts
                && outcome.stop == StopReason::EndTurn
            {
                *background_turn_ready =
                    match Box::pin(print_wait.next_turn(terminal, state, approve)).await {
                        Ok(ready) => ready,
                        Err(error) => return Flow::Exit(fail(&error.to_string())),
                    };
                if background.spend().exhausted() {
                    return Flow::Exit(finish_budget(terminal).await);
                }
            }
            if print
                && (!more_prompts && !*background_turn_ready
                    || format == print_output::Format::StreamJson)
            {
                if cli.background_input.is_some()
                    && *completed_turn
                    && let Some(output) = &mut terminal.structured_output
                {
                    output.set_background_turn_duration(
                        settings.show_turn_duration_preference().0,
                        settings.time_format_preference().0,
                    );
                }
                let deferred = noa_code_agent::is_deferred(&outcome.stop)
                    .then(|| sdk_hooks::deferred_tool_use(&state.history.0, cwd))
                    .flatten();
                let result = if let (Some(tool), Some(output)) =
                    (deferred, terminal.structured_output.as_mut())
                {
                    output.finish_deferred(&outcome.stop, &outcome.final_text, tool)
                } else {
                    match structured_answer {
                        Some(answer) if outcome.stop == StopReason::EndTurn => {
                            match terminal.structured_output.as_mut() {
                                Some(output) => output.finish_with_answer(
                                    &outcome.stop,
                                    &outcome.final_text,
                                    &answer,
                                ),
                                None => {
                                    write_print_report(None, &outcome.stop, &answer.to_string())
                                }
                            }
                        }
                        _ if displayed_api_error && terminal.structured_output.is_none() => {
                            write_print_text(&outcome.final_text)
                        }
                        _ => write_print_report(
                            terminal.structured_output.as_mut(),
                            &outcome.stop,
                            &outcome.final_text,
                        ),
                    }
                };
                if let Err(error) = result {
                    return Flow::Exit(fail(&format!("cannot write the result: {error}")));
                }
            }
            let rich = terminal.is_rich();
            *status = if more_prompts || *paused_for_background {
                ExitCode::SUCCESS
            } else if displayed_api_error {
                publish_report(&outcome.final_text, false, &mut terminal.reporter, false)
            } else {
                finish_report_with(
                    &outcome.stop,
                    &outcome.final_text,
                    &mut terminal.reporter,
                    rich,
                )
            };
            if !more_prompts
                && !matches!(outcome.stop, StopReason::Continue | StopReason::Interrupted)
                && !noa_code_agent::is_deferred(&outcome.stop)
            {
                let missing_gateway = matches!(
                    &outcome.stop,
                    StopReason::Failed(error)
                        if error.strip_prefix("protocol: ").is_some_and(
                            |message| message.starts_with(providers::NO_LLM_GATEWAY)
                        )
                );
                *background_result = Some((*status != ExitCode::SUCCESS, missing_gateway));
            }
            if !*paused_for_background && !is_conversation_ended(&outcome.stop) {
                let timing = (interactive_terminal
                    && *completed_turn
                    && *status == ExitCode::SUCCESS
                    && settings.show_turn_duration_preference().0)
                    .then(|| {
                        wall_clock::turn_summary(
                            turn_started.elapsed(),
                            Some(std::time::SystemTime::now()),
                            &settings.time_format_preference().0,
                        )
                    });
                terminal.finish_turn(
                    &outcome.stop,
                    *status == ExitCode::SUCCESS,
                    &outcome.final_text,
                    timing.as_deref(),
                );
                if *completed_turn && *status == ExitCode::SUCCESS {
                    let finished = std::time::Instant::now();
                    *recap_finished = Some(finished);
                    *response_finished = mcp_dialog.is_some().then_some(finished);
                    if !more_prompts
                        && !permission_rules.planning()
                        && let Some(prediction) = terminal.take_prompt_prediction()
                        && prompt_suggestions::within_rate_limits(
                            api.rate_limits.as_ref(),
                            suggestion_preference == Some(true),
                        )
                    {
                        let usage = state.journal.usage_recorder();
                        let tasks = terminal.background.clone();
                        if let Some(output) = &terminal.structured_output {
                            let work = Box::pin(prediction.run(
                                output.session_id().to_owned(),
                                usage,
                                tasks,
                            ));
                            if let Some(stream) = stream.as_mut() {
                                stream.set_prompt_suggestion(work);
                            } else {
                                let result = match work.await {
                                    Ok(Some(event)) => {
                                        print_output::write_line(&mut io::stdout(), &event)
                                    }
                                    Ok(None) => Ok(()),
                                    Err(error) => Err(error),
                                };
                                if let Err(error) = result {
                                    return Flow::Exit(fail(&format!(
                                        "cannot write the prompt suggestion: {error}"
                                    )));
                                }
                            }
                        } else if interactive_suggestions
                            && composer.as_ref().map_or_else(
                                || terminal.plain.can_suggest_prompt(),
                                tui::Composer::can_suggest_prompt,
                            )
                        {
                            terminal
                                .prompt_suggestion
                                .start(prediction.suggest(usage, tasks));
                        }
                    }
                }
            }
        }
    }
    Flow::Proceed(())
}
