use std::mem::take;
use std::ops::ControlFlow;

use noa_code_core::{Block, Message, ModelError, Role, StopReason, TokenUsage, Tool};

use super::super::history::{
    BUDGET_LIMIT_REACHED, append_hook_context, append_queued_inputs, compaction_summary,
    has_compaction_summary, record, recover_tool_batch, response_text, stop_for_budget,
};
use super::super::{AgentTurn, Outcome, TurnTools};
use super::TurnRun;
use crate::{AutoCompactionBoundary, Interrupt, MessageLog, StopFailure, compaction};

impl AgentTurn<'_> {
    pub(super) async fn prepare_request(
        &self,
        run: &mut TurnRun<'_, '_>,
        resuming: bool,
    ) -> Result<(), ModelError> {
        let agent = self.agent;
        if !resuming {
            if run.after_tools
                && !run.interrupt.as_ref().is_some_and(Interrupt::requested)
                && !run.pause.as_ref().is_some_and(Interrupt::requested)
            {
                append_queued_inputs(&mut run.messages, run.observer, &mut run.log, &agent.cx.cwd)?;
            }
            let mut context = run.observer.take_model_context_with_log(run.log.as_deref());
            let additional = run
                .observer
                .before_model_request_context_with_log(
                    run.messages.len(),
                    run.log
                        .as_mut()
                        .map(|log| &mut **log as &mut dyn MessageLog),
                )
                .await
                .map_err(|error| ModelError::Protocol(format!("cannot save session: {error}")))?;
            context.text.extend(additional);
            append_hook_context(context, None, &mut run.messages, run.observer, &mut run.log)?;
        }
        let blocks = if resuming {
            Vec::new()
        } else {
            run.observer.take_background_notifications()
        };
        if !blocks.is_empty() {
            let message = Message {
                role: Role::User,
                blocks: blocks.into_iter().map(Block::Text).collect(),
            };
            record(&mut run.log, |log| {
                run.observer
                    .before_background_notifications_recorded(&message, log)?;
                log.append_background_notification(&message)
            })?;
            if run.log.is_some() {
                run.observer.background_notifications_recorded(&message);
            }
            run.messages.push(message);
        }
        Ok(())
    }

    pub(super) async fn request_reply<'tools>(
        &mut self,
        run: &mut TurnRun<'_, '_>,
        candidates: &[&'tools dyn Tool],
        tools: &mut TurnTools<'tools>,
    ) -> Result<ControlFlow<Outcome, (StopReason, String)>, ModelError> {
        let Some(compaction::TurnRequestResult {
            response,
            usage: reply_usage,
        }) = self
            .send_turn_request(
                (candidates, tools),
                (
                    &mut run.messages,
                    &mut run.compaction,
                    run.compact_before,
                    &run.classifier_contexts,
                ),
                run.observer,
                &mut run.log,
                run.interrupt.as_ref(),
            )
            .await?
        else {
            if run.observer.budget_exhausted() {
                return stop_for_budget(take(&mut run.messages), &mut run.log)
                    .map(ControlFlow::Break);
            }
            if !run.interrupt.as_ref().is_some_and(Interrupt::requested)
                && run.pause.as_ref().is_some_and(Interrupt::requested)
            {
                record(&mut run.log, |log| {
                    if run.after_tools {
                        log.pause_turn_after_tools(run.remaining_model_requests)
                    } else {
                        log.pause_turn(run.remaining_model_requests)
                    }
                })?;
                return Ok(ControlFlow::Break(Outcome {
                    stop: StopReason::Continue,
                    final_text: String::new(),
                    messages: take(&mut run.messages),
                }));
            }
            return Ok(ControlFlow::Break(Outcome::interrupted(take(
                &mut run.messages,
            ))));
        };
        run.remaining_model_requests = run.remaining_model_requests.saturating_sub(1);
        if let Some(usage) = &reply_usage {
            run.observer.record_request_usage(usage).map_err(|error| {
                ModelError::Protocol(format!("cannot record model usage: {error}"))
            })?;
        }
        let response = match response {
            Ok(response) => response,
            Err(failure)
                if matches!(failure.error, ModelError::BudgetExceeded)
                    || run.observer.budget_exhausted() =>
            {
                if let Some(usage) = reply_usage {
                    record(&mut run.log, |log| log.record_summary_usage(usage))?;
                }
                return stop_for_budget(take(&mut run.messages), &mut run.log)
                    .map(ControlFlow::Break);
            }
            Err(failure) => {
                run.observer
                    .on_stop_failure(StopFailure::Request(&failure), run.interrupt.as_ref())
                    .await;
                return Ok(ControlFlow::Break(match &failure.error {
                    ModelError::ContextOverflow(detail) => {
                        Outcome::context_exceeded(take(&mut run.messages), detail)
                    }
                    _ => Outcome::failed(take(&mut run.messages), &failure),
                }));
            }
        };
        let reply_usage = reply_usage.expect("completed model reply has usage metrics");
        let usage =
            (reply_usage.tokens != TokenUsage::default()).then(|| reply_usage.tokens.clone());
        if let Some(cached) = response.cached_input_tokens {
            run.observer.on_cache_read(cached);
        }
        let final_text = response_text(&response.blocks);
        let message = Message {
            role: Role::Assistant,
            blocks: response.blocks,
        };
        let auto_compaction = has_compaction_summary(&message).then(|| AutoCompactionBoundary {
            pre_tokens: self.latest_usage.as_ref().and_then(|usage| {
                usage
                    .input_tokens
                    .map(|tokens| tokens.saturating_add(usage.output_tokens.unwrap_or_default()))
            }),
        });
        record(&mut run.log, |log| {
            log.record_metered_reply(&message, &response.stop, reply_usage, auto_compaction)
        })?;
        run.messages.push(message);
        self.latest_usage = usage;
        if let Some(boundary) = auto_compaction {
            run.observer.on_auto_compaction(boundary.pre_tokens);
        }
        run.observer
            .on_assistant_message(
                run.messages.last().expect("recorded assistant message"),
                &response.stop,
                run.interrupt.as_ref(),
            )
            .await;
        if run.observer.budget_exhausted() {
            if response.stop == StopReason::ToolUse {
                let stop = StopReason::Other(BUDGET_LIMIT_REACHED.into());
                recover_tool_batch(
                    &mut run.messages,
                    run.after,
                    Some(&stop),
                    run.observer,
                    &mut run.log,
                )?;
            }
            return stop_for_budget(take(&mut run.messages), &mut run.log).map(ControlFlow::Break);
        }
        if auto_compaction.is_some() {
            let summary =
                compaction_summary(run.messages.last().expect("recorded assistant message"))
                    .expect("compaction boundary has a summary");
            run.observer
                .after_auto_compaction_with_log(
                    summary,
                    run.interrupt.as_ref(),
                    run.log
                        .as_mut()
                        .map(|log| &mut **log as &mut dyn MessageLog),
                )
                .await;
        }
        Ok(ControlFlow::Continue((response.stop, final_text)))
    }
}
