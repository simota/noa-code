use super::turn::{can_continue_run, scheduled_run_error};
use super::*;

impl Runtime {
    pub(super) fn begin_turn(&self, terminal: &mut Terminal) {
        terminal.verification = None;
        terminal.latest_usage = None;
        terminal.structured_answer = None;
        terminal.last_user_message = None;
        terminal.invalid_structured_answer = false;
        terminal.structured_failures = 0;
        if let Some(links) = &terminal.footer_links {
            links.finish(false);
        }
        if !terminal.final_only && std::io::stdout().is_terminal() {
            let host = tui::issue_links::Host::for_directory(&self.agent.cx.cwd);
            terminal.response_line.set_issue_host(host.clone());
            if let Some(transcript) = &terminal.transcript {
                transcript.set_issue_host(host);
            }
        }
        terminal.begin_display_turn();
        if let Some(output) = &mut terminal.structured_output {
            output.start_model_turn();
        }
    }
}

pub(super) fn announce_turn(
    terminal: &mut Terminal,
    task: Option<&tui::Task>,
    goal_wakeup: bool,
    background_turn: bool,
    shell_response: bool,
) {
    let detail = task
        .and_then(|task| task.text.lines().next())
        .unwrap_or(if goal_wakeup {
            "Goal follow-up"
        } else if background_turn {
            "Background task result"
        } else if shell_response {
            "Responding to shell output"
        } else {
            "Resuming session"
        });
    terminal.reporter.report(AgentState::Working(detail));
    terminal.turn_started = Some(Instant::now());
    terminal.pending_calls.clear();
    terminal.failure_shown = false;
    if terminal.rich {
        tui::begin_activity("Waiting for the model");
        tui::take_dialog_shown();
        terminal.response_line.reset();
        if terminal.turns_shown > 0 {
            print!("\r\n");
        }
        terminal.turns_shown += 1;
        if !background_turn && !shell_response && task.is_none_or(|task| !task.is_channel()) {
            terminal.notice(
                "You",
                task.map(|task| task.text.as_str())
                    .unwrap_or("Resume the interrupted turn"),
                Color::Blue,
            );
        }
    }
}

pub(super) fn queue_task_input(
    task: Option<&tui::Task>,
    handoff: Option<&str>,
    checkpoint: Option<String>,
    terminal: &mut Terminal,
    log: &mut SessionJournal,
) {
    let (turn_effort, turn_model) = terminal
        .queued_request_models
        .read()
        .expect("pending effort")
        .as_ref()
        .map_or((None, None), |pending| {
            (pending.turn_effort.clone(), pending.turn_model())
        });
    let input = task.map(|task| TaskInput {
        text: task.text.clone(),
        findings: task.findings.clone(),
        turn_effort,
        invoked_skills: task.invoked_skill_bodies(),
        handoff: handoff
            .and_then(|brief| brief.strip_prefix(HANDOFF_START)?.strip_suffix(HANDOFF_END))
            .map(str::to_owned),
        checkpoint,
        message_uuid: terminal
            .structured_output
            .as_ref()
            .and_then(print_output::Output::input_uuid)
            .map(str::to_owned),
    });
    terminal.pending_checkpoint = input.as_ref().and_then(TaskInput::file_checkpoint);
    let turn_model = turn_model.filter(|_| input.is_some());
    log.set_next_task_with_model(input, turn_model);
}

pub(super) fn prepare_scheduled_turn(
    task: Option<&tui::Task>,
    stop: Option<&StopReason>,
    unscheduled: bool,
    prompt: &mut Option<Vec<Block>>,
    terminal: &mut Terminal,
    log: &mut SessionJournal,
) -> Result<Option<crate::scheduled_tasks::LoopTurn>, ModelError> {
    let schedules = terminal.background.schedules();
    let (loop_turn, loop_context) = if let Some(task) = task {
        let fired = task.scheduled.as_deref();
        let prepared = schedules
            .prepare_turn(&task.text, fired, terminal.slash_commands)
            .map_err(scheduled_run_error)?;
        if let Some(run) = crate::scheduled_tasks::usage_run(&task.text, fired, prepared.0.as_ref())
            .map_err(scheduled_run_error)?
        {
            log.start_scheduled_run(run).map_err(scheduled_run_error)?;
        } else {
            log.clear_scheduled_run().map_err(scheduled_run_error)?;
        }
        prepared
    } else if stop == Some(&StopReason::Continue) && log.paused_turn_requests().is_some() {
        (schedules.resume_turn(), None)
    } else {
        if unscheduled || !stop.is_some_and(can_continue_run) {
            log.clear_scheduled_run().map_err(scheduled_run_error)?;
        }
        (None, None)
    };
    if let Some(id) = &log.context().active_scheduled_run {
        agent_profiles::SESSION_USAGE.with(|recorder| {
            recorder
                .as_ref()
                .expect("turn usage recorder")
                .set_scheduled_run(id);
        });
    }
    if let Some(context) = loop_context {
        prompt
            .as_mut()
            .expect("scheduled task prompt")
            .push(Block::ModelContext(context));
    }
    Ok(loop_turn)
}
