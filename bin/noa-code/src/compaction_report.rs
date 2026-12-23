use std::io;
use std::path::Path;
use std::process::ExitCode;

use noa_code_agent::normalize_session_name;
use noa_code_core::{ModelError, StopReason};
use noa_code_noa::Reporter;
use noa_code_tools::ClaudePermissionMode;

use crate::print_notices::write_print_report;
use crate::run_exit::{fail, finish_report, publish};
use crate::runtime::{Compaction, Terminal};
use crate::sdk_hooks::EndReason;
use crate::session_start::SessionStart;
use crate::settings::DirectorySettings;
use crate::{print_output, sdk_hooks, sessions, tui};

pub(crate) const COMPACTION_UNAVAILABLE: &str = "/compact isn't available in this environment.";

pub(crate) enum CompactionReport {
    Compacted,
    Empty,
    Blocked(String),
    Stopped(StopReason, String),
}

pub(crate) fn record_compaction(
    result: Result<Compaction, ModelError>,
    state: &mut sessions::ConversationState,
) -> io::Result<CompactionReport> {
    Ok(match result {
        Ok(Compaction::Summary(summary)) => {
            state.compact(summary)?;
            let _ = state.local_gc_if_enabled();
            CompactionReport::Compacted
        }
        Ok(Compaction::Empty) => CompactionReport::Empty,
        Ok(Compaction::Blocked(report)) => CompactionReport::Blocked(report),
        Ok(Compaction::Interrupted) => {
            CompactionReport::Stopped(StopReason::Interrupted, "Compaction interrupted.".into())
        }
        Err(error) => CompactionReport::Stopped(
            StopReason::Other("compaction failed".into()),
            format!("Cannot compact: {error}"),
        ),
    })
}

pub(crate) fn finish_compaction(
    outcome: CompactionReport,
    terminal: &mut Terminal,
    print: bool,
) -> io::Result<ExitCode> {
    let (stop, report) = match &outcome {
        CompactionReport::Compacted => (&StopReason::EndTurn, noa_code_agent::COMPACTED_REPORT),
        CompactionReport::Empty => (&StopReason::EndTurn, "No messages to compact."),
        CompactionReport::Blocked(report) => (&StopReason::EndTurn, report.as_str()),
        CompactionReport::Stopped(stop, report) => (stop, report.as_str()),
    };
    let mut published = report;
    if print {
        if matches!(&outcome, CompactionReport::Blocked(_)) {
            if let Some(output) = &mut terminal.structured_output {
                output.command_result(report, "compact")?;
            } else {
                write_print_report(None, stop, report)?;
            }
        } else if *stop == StopReason::EndTurn {
            published = "";
            if let Some(output) = &mut terminal.structured_output {
                output.finish_local("", Some("compact"))?;
            } else {
                write_print_report(None, stop, "")?;
            }
        } else {
            write_print_report(terminal.structured_output.as_mut(), stop, report)?;
        }
    } else if *stop == StopReason::EndTurn {
        if let Some(transcript) = &terminal.transcript {
            transcript.closing_notice("Context", report, tui::transcript::Tone::Info);
        }
        println!("{report}");
    } else if let Some(transcript) = &terminal.transcript {
        transcript.closing_notice("Context", report, tui::transcript::Tone::Failure);
    }
    let unchecked_failure = terminal
        .structured_output
        .as_ref()
        .is_some_and(print_output::Output::has_unchecked_no_check_in_session);
    Ok(publish(
        published,
        *stop == StopReason::EndTurn && !unchecked_failure,
        &mut terminal.reporter,
    ))
}

pub(crate) async fn print_clear(
    start: SessionStart<'_>,
    (command, name): (&str, &str),
    mut structured: Option<&mut print_output::Output>,
    (cwd, directories, permission): (&Path, &DirectorySettings, ClaudePermissionMode),
    init: impl FnOnce(&mut print_output::Output),
) -> ExitCode {
    let name = match (!name.is_empty())
        .then(|| normalize_session_name(name))
        .transpose()
    {
        Ok(name) => name,
        Err(error) => return fail(&error.to_string()),
    };
    match start.activate() {
        Ok(Some(session)) => {
            if let Some(name) = name
                && let Err(error) = session.into_journal().rename(&name)
            {
                return fail(&format!("cannot name the previous conversation: {error}"));
            }
        }
        Ok(None) => {}
        Err(error) => return fail(&error),
    }
    directories.end_session(cwd, EndReason::Clear).await;
    if let Some(output) = &mut structured
        && let Err(error) = output.begin_clear_conversation()
    {
        return fail(&format!("cannot write the result: {error}"));
    }
    if let Err(error) = directories.start_session(
        None,
        structured.as_ref().map(|output| output.session_id()),
        false,
        true,
    ) {
        return fail(&format!("cannot prepare session hooks: {error}"));
    }
    let source = sdk_hooks::StartSource::Clear;
    if directories.needs_session_start(source) {
        let mut input = directories.start_input(cwd);
        input["permission_mode"] = serde_json::json!(permission.name());
        let feedback = sdk_hooks::start_session(directories, cwd, input, source, None, None).await;
        for notice in feedback.notices {
            if let Some(output) = &mut structured {
                output.event(notice);
            } else if let Some(content) = notice["content"].as_str() {
                eprintln!("{}", tui::safe_text(content));
            }
        }
    }
    let result = match structured {
        Some(output) => {
            init(output);
            output.finish_local("", Some(command))
        }
        None => write_print_report(None, &StopReason::EndTurn, ""),
    };
    if let Err(error) = result {
        return fail(&format!("cannot write the result: {error}"));
    }
    finish_report(&StopReason::EndTurn, "", &mut Reporter::from_env())
}
