use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use noa_code_agent::is_conversation_ended;
use noa_code_core::StopReason;
use noa_code_noa::{AgentState, Reporter, result_path, write_result};

use crate::print_notices::write_print_report;
use crate::runtime::Terminal;
use crate::sdk_hooks::EndReason;
use crate::settings::DirectorySettings;
use crate::{managed_sessions, print_output, tui};

pub(crate) fn prompt_input_exit(
    session_end: &mut Option<(PathBuf, DirectorySettings, EndReason)>,
    status: ExitCode,
) -> ExitCode {
    if let Some((_, _, reason)) = session_end {
        *reason = EndReason::PromptInputExit;
    }
    status
}

pub(crate) fn fail_run(terminal: &mut Terminal, error: &str) -> ExitCode {
    let stop = StopReason::Failed(error.to_owned());
    if let Err(write_error) = write_print_report(terminal.structured_output.as_mut(), &stop, error)
    {
        return fail(&format!("cannot write the result: {write_error}"));
    }
    finish_report(&stop, error, &mut terminal.reporter)
}

pub(crate) fn finish_report(stop: &StopReason, text: &str, reporter: &mut Reporter) -> ExitCode {
    finish_report_with(stop, text, reporter, false)
}

pub(crate) fn finish_report_with(
    stop: &StopReason,
    text: &str,
    reporter: &mut Reporter,
    rich: bool,
) -> ExitCode {
    if *stop == StopReason::EndTurn
        || is_conversation_ended(stop)
        || matches!(stop, StopReason::Other(reason) if reason == noa_code_agent::TOOL_HOOK_STOPPED || reason == noa_code_agent::TOOL_DEFERRED)
    {
        publish(text, true, reporter)
    } else if rich && matches!(stop, StopReason::Interrupted | StopReason::Failed(_)) {
        publish_report(text, false, reporter, false)
    } else if matches!(
        stop,
        StopReason::Interrupted | StopReason::Failed(_) | StopReason::ContextExceeded
    ) {
        publish(text, false, reporter)
    } else {
        publish(&format!("stopped: {stop:?}\n\n{text}"), false, reporter)
    }
}

pub(crate) async fn finish_budget(terminal: &mut Terminal) -> ExitCode {
    terminal.finish_background().await;
    let message = noa_code_agent::BUDGET_LIMIT_REACHED;
    let stop = StopReason::Other(message.into());
    if let Err(error) = write_print_report(terminal.structured_output.as_mut(), &stop, message) {
        return fail(&format!("cannot write the result: {error}"));
    }
    publish(message, false, &mut terminal.reporter)
}

pub(crate) async fn finish_background_budget(terminal: &mut Terminal) -> ExitCode {
    if let Some(output) = &mut terminal.structured_output {
        output.begin_background_turn();
    }
    finish_budget(terminal).await
}

pub(crate) fn publish(report: &str, ok: bool, reporter: &mut Reporter) -> ExitCode {
    publish_report(report, ok, reporter, true)
}

pub(crate) fn publish_report(
    report: &str,
    ok: bool,
    reporter: &mut Reporter,
    show_error: bool,
) -> ExitCode {
    if let Some(path) = result_path()
        && let Err(e) = write_result(&path, report)
    {
        let error = format!("cannot write {}: {e}", path.display());
        eprintln!("noa-code: {error}");
        reporter.report(AgentState::Error(&error));
        return ExitCode::FAILURE;
    }
    if ok {
        reporter.report(AgentState::Done(report.lines().next().unwrap_or("")));
        ExitCode::SUCCESS
    } else {
        if show_error {
            let prefix = if tui::screen_reader::enabled() {
                "error"
            } else {
                "noa-code"
            };
            eprintln!(
                "{prefix}: {}",
                tui::safe_text(report.lines().next().unwrap_or(""))
            );
        }
        reporter.report(AgentState::Error(report.lines().next().unwrap_or("")));
        ExitCode::FAILURE
    }
}

pub(crate) fn fail(message: &str) -> ExitCode {
    publish(message, false, &mut Reporter::from_env())
}

pub(crate) fn fail_startup(
    emit_json: bool,
    reason: &str,
    message: &str,
    session_id: Option<&str>,
) -> ExitCode {
    if emit_json {
        let id = session_id
            .map(str::to_owned)
            .or_else(|| managed_sessions::random_session_id().ok())
            .unwrap_or_default();
        let _ = print_output::write_startup_failure_result(
            &mut io::stdout().lock(),
            reason,
            message,
            &id,
        );
    }
    fail(message)
}
