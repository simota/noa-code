use std::path::Path;

use noa_code_agent::{Interrupt, Outcome, response_text};
use noa_code_core::{Role, StopReason, ToolOutput};

use crate::{sdk_hooks, worktree};

use super::delegator::ActiveWorktree;

pub(super) fn target_label(id: &str, name: Option<&str>) -> String {
    match name {
        Some(name) => format!("\nAgent ID: {id}\nAgent name: {name}"),
        None => format!("\nAgent ID: {id}"),
    }
}

pub(super) fn report(kind: &str, note: &str, outcome: &Outcome) -> ToolOutput {
    if outcome.stop == StopReason::EndTurn {
        ToolOutput::ok(format!(
            "Report from subagent {kind}{note}\n\n{}",
            outcome.final_text
        ))
    } else {
        let partial = match &outcome.stop {
            StopReason::Other(reason)
                if reason.starts_with("stopped after ") && outcome.final_text.is_empty() =>
            {
                outcome
                    .messages
                    .iter()
                    .rev()
                    .find(|message| message.role == Role::Assistant)
                    .map(|message| response_text(&message.blocks))
            }
            _ => None,
        };
        let text = partial.as_deref().unwrap_or(&outcome.final_text);
        ToolOutput::error(format!(
            "Subagent {kind} stopped ({:?}){note}\n\n{text}",
            outcome.stop
        ))
    }
}

pub(crate) async fn reviewed_report(
    cwd: &Path,
    kind: &str,
    note: &str,
    outcome: &Outcome,
    interrupt: Option<&Interrupt>,
) -> ToolOutput {
    let mut output = report(kind, note, outcome);
    if let Some(hooks) = sdk_hooks::active_tool_hooks()
        && let Some(warning) = hooks
            .subagent_report_warning(cwd, kind, &outcome.messages, &output.content, interrupt)
            .await
    {
        output.content = format!("{warning}\n\n{}", output.content);
    }
    output
}

pub(super) async fn finish_worktree(
    temporary: Option<ActiveWorktree>,
    completed: bool,
) -> (String, bool) {
    use worktree::Cleanup;
    let Some(ActiveWorktree {
        checkout: temporary,
        language,
    }) = temporary
    else {
        return (String::new(), false);
    };
    drop(language);
    let path = temporary.path().to_owned();
    match tokio::task::spawn_blocking(move || temporary.finish(completed)).await {
        Ok(Ok(Cleanup::Kept)) => (format!("\nWorktree: {}", path.display()), false),
        Ok(Ok(Cleanup::Removed)) => (
            "\nTemporary worktree removed after a clean run.".into(),
            true,
        ),
        Ok(Ok(Cleanup::BranchKept(reference))) => (
            format!("\nTemporary worktree removed. Branch retained: {reference}"),
            false,
        ),
        Ok(Err(error)) => (
            format!("\nWorktree cleanup failed at {}: {error}", path.display()),
            false,
        ),
        Err(error) => (
            format!(
                "\nWorktree cleanup did not finish at {}: {error}",
                path.display()
            ),
            false,
        ),
    }
}
