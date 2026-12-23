use std::io;
use std::time::Instant;

use noa_code_agent::{
    GoalEvaluation, GoalVerdict, HookFeedback, Interrupt, SessionJournal, StopCheck, StopFailure,
};
use noa_code_core::{Block, ModelError, StopReason};
use serde_json::Value;

use super::Session;
use super::evaluation::evaluate;
use super::progress::Resolution;
use super::status::{evaluation_title, notice};

const NO_TOOL_LIMIT: usize = 3;

impl Session {
    pub(crate) async fn before_stop(
        &self,
        check: StopCheck<'_>,
        feedback: &mut HookFeedback,
        interrupt: Option<&Interrupt>,
    ) {
        let Some(evaluator) = &self.evaluator else {
            return;
        };
        let condition = {
            let mut progress = self.progress.lock().expect("goal progress");
            let Some(condition) = progress.condition.clone() else {
                return;
            };
            progress.background_finished();
            condition
        };
        if evaluator.spend.exhausted() {
            return;
        }
        let evaluation = evaluate(evaluator, &condition, check.messages, &self.progress);
        let evaluate = async {
            match interrupt {
                Some(interrupt) => interrupt.until(evaluation).await,
                None => Some(evaluation.await),
            }
        };
        let result = match self
            .turn_control
            .as_ref()
            .and_then(|control| control.clear.as_ref())
        {
            Some(clear) => clear.until(evaluate).await.flatten(),
            None => evaluate.await,
        };
        let Some(result) = result else { return };
        let mut progress = self.progress.lock().expect("goal progress");
        let (verdict, reason) = match result {
            Ok(result) => result,
            Err(error) => {
                feedback.notices.push(notice(format!(
                    "Goal paused: evaluator unavailable ({})",
                    crate::tui::safe_text(&error.to_string())
                )));
                return;
            }
        };
        let used_tools = check.messages[progress.seen.min(check.messages.len())..]
            .iter()
            .any(|message| {
                message
                    .blocks
                    .iter()
                    .any(|block| matches!(block, Block::ToolResult { .. }))
            });
        progress.seen = check.messages.len();
        progress.without_tools = if used_tools {
            0
        } else {
            progress.without_tools + 1
        };
        progress.evaluated += 1;
        progress.latest = Some(reason.clone());
        let evaluation = GoalEvaluation {
            condition: condition.to_string(),
            verdict,
            reason: reason.clone(),
            elapsed_seconds: progress.started.elapsed().as_secs(),
            evaluated: progress.evaluated,
            tokens: progress.tokens,
        };
        if verdict != GoalVerdict::Continue {
            progress.resolved = Some(Resolution::Evaluated(evaluation));
            return;
        }
        feedback.goal_evaluation = Some(evaluation);
        let report = if progress.without_tools >= NO_TOOL_LIMIT {
            format!("Goal paused after {NO_TOOL_LIMIT} evaluations without tool activity: {reason}")
        } else {
            feedback.context.push(format!(
                "Continue working toward this goal: {condition}\nLatest evaluation: {reason}"
            ));
            format!("Goal still active: {reason}")
        };
        feedback.notices.push(notice(report));
    }

    pub(crate) fn on_failure(
        &mut self,
        failure: &StopFailure<'_>,
        now: Instant,
        allows_retry: impl FnOnce() -> bool,
    ) -> Option<Value> {
        self.evaluator.as_ref()?;
        let (reason, unrecoverable, transient) = match failure {
            StopFailure::ContextLimit => ("context limit exceeded".into(), true, false),
            StopFailure::MaxTokens => ("response reached the output limit".into(), false, false),
            StopFailure::Request(failure) => {
                let error = &failure.error;
                let kind = crate::sdk_hooks::failure_kind(error);
                let unrecoverable = matches!(error, ModelError::ContextOverflow(_))
                    || matches!(kind, "billing_error" | "model_not_found")
                    || kind == "authentication_failed"
                        && !crate::settings::provider_managed_by_host();
                let transient = !matches!(
                    kind,
                    "rate_limit"
                        | "authentication_failed"
                        | "billing_error"
                        | "model_not_found"
                        | "invalid_request"
                ) && !matches!(error, ModelError::Http { status: 429, .. })
                    && (error.is_transient()
                        || matches!(error, ModelError::Http { status: 408, .. }));
                (
                    crate::tui::safe_text(&error.to_string()),
                    unrecoverable,
                    transient,
                )
            }
        };
        let mut progress = self.progress.lock().expect("goal progress");
        progress.background_finished();
        progress.retry_at = None;
        Some(if unrecoverable {
            progress.resolved = Some(Resolution::Unrecoverable);
            notice(format!(
                "Goal cleared after an unrecoverable error ({reason}). Run /goal again to continue."
            ))
        } else if transient
            && self.interactive
            && self.checkin_interval.is_some()
            && allows_retry()
            && let Some(delay) = progress.retry(now)
        {
            notice(format!(
                "Goal still active: {reason}. Retrying in {}s.",
                delay.as_secs()
            ))
        } else {
            notice(format!("Goal paused: {reason}"))
        })
    }

    pub(crate) fn paused_by_hook(&mut self) -> Option<Value> {
        self.evaluator.as_ref()?;
        self.pause_idle();
        Some(notice("Goal paused: a hook ended the turn.".into()))
    }

    pub(crate) fn finish(
        &mut self,
        journal: &mut SessionJournal,
        after: usize,
        stop: &StopReason,
    ) -> io::Result<Option<Value>> {
        let mut report = if matches!(stop, StopReason::Other(reason) if reason == noa_code_agent::TOOL_HOOK_STOPPED)
        {
            self.paused_by_hook()
        } else {
            None
        };
        let mut progress = self.progress.lock().expect("goal progress");
        self.wakeup = None;
        if *stop != StopReason::EndTurn {
            progress.background_finished();
        } else {
            progress.retries = 0;
        }
        if !matches!(stop, StopReason::Failed(_)) {
            progress.retry_at = None;
        }
        match progress.resolved.take() {
            Some(Resolution::Evaluated(evaluation))
                if evaluation.verdict == GoalVerdict::Impossible
                    || *stop == StopReason::EndTurn =>
            {
                journal.record_goal_evaluation(after, &evaluation)?;
                report = Some(notice(format!(
                    "{}: {}",
                    evaluation_title(evaluation.verdict),
                    evaluation.reason
                )));
            }
            Some(Resolution::Unrecoverable) => journal.set_goal(None)?,
            _ => {}
        }
        if journal.context().goal.is_none() {
            progress.condition = None;
            progress.background_finished();
            progress.retry_at = None;
        }
        self.evaluator = None;
        Ok(report)
    }
}
