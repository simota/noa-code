use std::io;

use noa_code_core::StopReason;

use crate::print_notices::write_print_report;
use crate::runtime::Terminal;
use crate::{goal, print_output, sessions, settings};

pub(crate) enum GoalAction {
    Notice(String),
    Start(String),
}

pub(crate) fn apply_goal(
    command: goal::Command<'_>,
    settings: &settings::Settings,
    terminal: &mut Terminal,
    state: &mut sessions::ConversationState,
) -> io::Result<GoalAction> {
    if !settings.allows_session_goal() {
        return Ok(GoalAction::Notice(goal::UNAVAILABLE.into()));
    }
    terminal.goal.sync(&state.journal);
    let action = match command {
        goal::Command::Status => GoalAction::Notice(terminal.goal.status(state.journal.context())),
        goal::Command::Clear => GoalAction::Notice(terminal.goal.clear(Some(&mut state.journal))?),
        goal::Command::Set(condition) => match goal::validate(condition) {
            Ok(condition) => {
                terminal.goal.set(&mut state.journal, condition)?;
                GoalAction::Start(condition.to_owned())
            }
            Err(error) => GoalAction::Notice(error.into()),
        },
    };
    terminal.publish_goal(settings);
    Ok(action)
}

pub(crate) fn local_goal(command: goal::Command<'_>, settings: &settings::Settings) -> bool {
    !settings.allows_session_goal()
        || !matches!(command, goal::Command::Set(condition) if goal::validate(condition).is_ok())
}

pub(crate) fn write_goal_notice(
    output: Option<&mut print_output::Output>,
    report: &str,
) -> io::Result<()> {
    match output {
        Some(output) => output.finish_local(report, Some("goal")),
        None => write_print_report(None, &StopReason::EndTurn, report),
    }
}
