use noa_code_tools::PlanDraft;
use std::io::{self, Write};
use std::path::Path;

use noa_code_core::{PlanDraftCheckpoint, ToolOutput};
use noa_code_noa::{AgentState, Reporter};
use noa_code_tools::ClaudePermissionMode;

use super::Controls;
use crate::{runtime, tui};

enum PlanReview {
    Approve(ClaudePermissionMode, bool),
    Feedback(String),
    Cancel,
}

impl Controls {
    pub(super) fn review_plan(
        &self,
        rich: bool,
        checkpoint: &mut PlanDraftCheckpoint<'_>,
        mut choose: impl FnMut(&str, &str, bool, bool) -> io::Result<tui::PlanChoice>,
    ) -> Result<ToolOutput, String> {
        let (plan, mut text) = self.reviewable_plan()?;
        let (faster_mode, faster_label) = self.faster_approval();
        let mut reporter = Reporter::from_env();
        reporter.report(AgentState::Permission("Review implementation plan"));
        let mut review = || {
            choose_plan_review(
                &plan,
                &mut text,
                checkpoint,
                &mut choose,
                (faster_mode, faster_label),
                self.show_context_clear,
                rich,
            )
        };
        let result = if rich {
            tui::with_dialog(review)
        } else {
            review()
        };
        reporter.report(AgentState::Working("Continuing after plan review"));
        let output = match result {
            Ok(PlanReview::Approve(_, _))
                if runtime::active_interrupt().is_some_and(|interrupt| interrupt.requested()) =>
            {
                ToolOutput::error("Plan review was interrupted before approval.")
            }
            Ok(PlanReview::Approve(mode, clear_context)) => {
                self.approve_plan(text, mode, clear_context)?
            }
            Ok(PlanReview::Feedback(feedback)) => ToolOutput::error(format!(
                "The user requests changes to the plan. Stay in plan mode.\n\n{}",
                feedback.trim()
            )),
            Ok(PlanReview::Cancel) => {
                if let Some(interrupt) = runtime::active_interrupt() {
                    interrupt.request();
                }
                ToolOutput::error(
                    "The user closed plan review. Stay in plan mode and wait for a follow-up.",
                )
            }
            Err(error) => ToolOutput::error(error),
        };
        Ok(output)
    }

    fn faster_approval(&self) -> (ClaudePermissionMode, &'static str) {
        if matches!(self.initial_name, "full" | "bypassPermissions")
            && self
                .validate(ClaudePermissionMode::BypassPermissions)
                .is_ok()
        {
            (
                ClaudePermissionMode::BypassPermissions,
                "use bypass permissions",
            )
        } else if self.validate(ClaudePermissionMode::Auto).is_ok() {
            (ClaudePermissionMode::Auto, "continue in Auto mode")
        } else {
            (
                ClaudePermissionMode::AcceptEdits,
                "automatically accept edits",
            )
        }
    }
}

fn choose_plan_review(
    plan: &PlanDraft,
    text: &mut String,
    checkpoint: &mut PlanDraftCheckpoint<'_>,
    choose: &mut impl FnMut(&str, &str, bool, bool) -> io::Result<tui::PlanChoice>,
    (faster_mode, faster_label): (ClaudePermissionMode, &str),
    show_context_clear: bool,
    rich: bool,
) -> Result<PlanReview, String> {
    let read = || {
        plan.read()
            .map_err(|error| format!("Cannot read plan: {error}"))
    };
    loop {
        match choose(text, faster_label, show_context_clear, rich)
            .map_err(|error| error.to_string())?
        {
            tui::PlanChoice::ClearContext => {
                return Ok(PlanReview::Approve(faster_mode, true));
            }
            tui::PlanChoice::Fast => return Ok(PlanReview::Approve(faster_mode, false)),
            tui::PlanChoice::Manual => {
                return Ok(PlanReview::Approve(ClaudePermissionMode::Manual, false));
            }
            tui::PlanChoice::Feedback => {
                eprint!("What should change? ");
                io::stderr().flush().map_err(|error| error.to_string())?;
                let feedback = crate::terminal_reply(&io::stdin(), rich)
                    .map_err(|error| error.to_string())?
                    .filter(|feedback| !feedback.trim().is_empty());
                return Ok(feedback.map_or(PlanReview::Cancel, PlanReview::Feedback));
            }
            tui::PlanChoice::Cancel => return Ok(PlanReview::Cancel),
            tui::PlanChoice::Edit => {
                if let Err(error) = edit_plan(plan.path(), rich) {
                    eprintln!("{error}");
                }
                match read() {
                    Ok(updated) => {
                        if updated != *text {
                            checkpoint(&updated)
                                .map_err(|error| format!("Cannot save plan draft: {error}"))?;
                        }
                        *text = updated;
                        if text.trim().is_empty() {
                            eprintln!("The plan draft is empty.");
                            return Ok(PlanReview::Cancel);
                        }
                    }
                    Err(error) => {
                        eprintln!("{error}");
                        return Ok(PlanReview::Cancel);
                    }
                }
            }
        }
    }
}

fn edit_plan(path: &Path, rich: bool) -> io::Result<()> {
    match tui::open_in_editor(path, rich, "noa-code-plan")? {
        Some(status) if status.success() => Ok(()),
        Some(_) => Err(io::Error::other(
            "The plan editor did not complete successfully.",
        )),
        None => Err(io::Error::other("Set VISUAL or EDITOR to edit the plan.")),
    }
}
