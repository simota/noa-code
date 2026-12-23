use noa_code_agent::{GoalVerdict, SessionContext};
use serde_json::{Value, json};

use super::EMPTY;

pub(crate) fn status_of(condition: Option<&str>) -> String {
    condition.map_or_else(
        || EMPTY.into(),
        |text| format!("Goal active: {}", crate::tui::safe_text(text)),
    )
}

pub(crate) fn evaluation_title(verdict: GoalVerdict) -> &'static str {
    match verdict {
        GoalVerdict::Continue => "Goal still active",
        GoalVerdict::Achieved => "Goal achieved",
        GoalVerdict::Impossible => "Goal cleared as impossible",
    }
}

pub(crate) fn saved_status(context: Option<&SessionContext>) -> String {
    if let Some(condition) = context.and_then(|context| context.goal.as_deref()) {
        return status_with_progress(status_of(Some(condition)), 0, 0, None);
    }
    completed_status(context)
}

pub(super) fn completed_status(context: Option<&SessionContext>) -> String {
    let achieved = context.and_then(|context| {
        context
            .goal_evaluations
            .iter()
            .rev()
            .map(|(_, evaluation)| evaluation)
            .find(|report| report.verdict == GoalVerdict::Achieved)
    });
    achieved.map_or_else(
        || EMPTY.into(),
        |report| {
            status_with_progress(
                format!(
                    "Goal achieved: {}",
                    crate::tui::safe_text(&report.condition)
                ),
                report.elapsed_seconds,
                report.tokens,
                Some((report.evaluated, &report.reason)),
            )
        },
    )
}

pub(super) fn status_with_progress(
    mut status: String,
    elapsed: u64,
    tokens: u64,
    latest: Option<(usize, &str)>,
) -> String {
    use std::fmt::Write as _;
    let _ = write!(
        status,
        "\nElapsed: {}m {:02}s\nTokens: {tokens}",
        elapsed / 60,
        elapsed % 60,
    );
    if let Some((evaluated, reason)) = latest {
        let reason = crate::tui::safe_text(reason);
        let _ = write!(
            status,
            "\nTurns evaluated: {evaluated}\nLatest evaluation: {reason}"
        );
    }
    status
}

pub(crate) fn notice(message: String) -> Value {
    json!({"type":"system","subtype":"goal_status","content":message})
}

pub(crate) fn work_prompt(condition: &str) -> String {
    format!("Work toward this completion condition:\n{condition}")
}
