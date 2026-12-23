use std::mem::take;
use std::ops::ControlFlow;
use std::sync::Arc;

use noa_code_core::{Block, Message, ModelError, Role, StopReason};
use serde_json::Value;

use super::super::history::{append, append_hook_context, record, stop_by_hook, stop_for_budget};
use super::super::tools::ToolBatchResult;
use super::super::{AgentTurn, Outcome, TurnTools, advance_turn, unexpected_turn_step};
use super::TurnRun;
use crate::{
    ContextCompaction, HookFeedback, Interrupt, MessageLog, TOOL_DEFERRED, TurnEvent, TurnStep,
    end_conversation,
};

impl AgentTurn<'_> {
    pub(super) async fn run_tool_batch(
        &mut self,
        run: &mut TurnRun<'_, '_>,
        tools: &TurnTools<'_>,
        resuming: bool,
        final_text: &mut String,
    ) -> Result<ControlFlow<Outcome, (TurnStep, Option<Value>)>, ModelError> {
        let agent = self.agent;
        let tool_context = run.compaction.as_ref().map_or_else(
            || std::borrow::Cow::Borrowed(run.messages.as_slice()),
            |compaction| compaction.project(&run.messages, None),
        );
        let parent = if run.observer.capture_fork_parent() {
            let answer = &run.messages[run.messages.len() - 1];
            let invokes = |tool: &str| {
                answer
                    .blocks
                    .iter()
                    .any(|block| matches!(block, Block::ToolCall { name, .. } if name == tool))
            };
            if invokes("Agent") {
                self.fork_parent(
                    &run.messages[..run.messages.len() - 1],
                    run.compaction.as_ref(),
                    &tools.available,
                )
            } else if invokes("SendMessage") {
                self.fork_parent(&[], None, &tools.available)
            } else {
                None
            }
            .map(Arc::new)
        } else {
            None
        };
        run.observer.set_fork_parent(parent);
        let directory = run
            .log
            .as_deref()
            .and_then(MessageLog::tool_result_directory)
            .map(Arc::from);
        let batch = noa_code_core::tool_results::scope(
            directory,
            agent.run_tools(
                (&tool_context, resuming, run.messages.len()),
                &tools.specs,
                &tools.available,
                run.interrupt.as_ref(),
                (run.observer, &mut run.schedule),
                &mut run.log,
            ),
        )
        .await;
        run.observer.set_fork_parent(None);
        let Some(ToolBatchResult {
            message: results,
            calls,
            answer,
            approved_plan,
            stop_after,
            conversation_ended,
            classifier_contexts: notes,
        }) = batch?
        else {
            return Ok(ControlFlow::Break(Outcome {
                stop: StopReason::Other(TOOL_DEFERRED.into()),
                final_text: String::new(),
                messages: take(&mut run.messages),
            }));
        };
        run.classifier_contexts.extend(notes);
        if conversation_ended {
            record(&mut run.log, |log| log.finish_ended_conversation(&results))?;
            run.observer.on_message(&results, None);
            run.messages.push(results);
            return Ok(ControlFlow::Break(end_conversation::outcome(take(
                &mut run.messages,
            ))));
        }
        if let Some(plan) = approved_plan {
            let context = ContextCompaction::from_approved_plan(run.messages.len() + 1, plan.text)
                .map_err(|error| ModelError::Protocol(error.to_string()))?;
            record(&mut run.log, |log| {
                log.finish_tool_batch_with_approval(&results, &context, &plan.permission_mode)
            })?;
            run.compaction = Some(context);
            self.latest_usage = None;
        } else {
            record(&mut run.log, |log| log.finish_tool_batch(&results))?;
        }
        run.observer.on_message(&results, None);
        run.messages.push(results);
        if run.observer.budget_exhausted() {
            return stop_for_budget(take(&mut run.messages), &mut run.log).map(ControlFlow::Break);
        }
        if run.interrupt.as_ref().is_some_and(Interrupt::requested) {
            return Ok(ControlFlow::Break(Outcome::interrupted(take(
                &mut run.messages,
            ))));
        }
        let batch_feedback = if !calls.is_empty()
            && let Some(interceptor) = run.observer.tool_interceptor()
        {
            interceptor
                .complete_batch(
                    &calls,
                    run.messages.last().expect("recorded tool results"),
                    run.interrupt.as_ref(),
                )
                .await
        } else {
            HookFeedback::default()
        };
        if run.interrupt.as_ref().is_some_and(Interrupt::requested) {
            return Ok(ControlFlow::Break(Outcome::interrupted(take(
                &mut run.messages,
            ))));
        }
        for notice in batch_feedback.notices {
            run.observer.on_tool_notice(notice);
        }
        append_hook_context(
            batch_feedback.context,
            None,
            &mut run.messages,
            run.observer,
            &mut run.log,
        )?;
        let stop_after = stop_after.or(batch_feedback.stop_after);
        if let Some(reason) = stop_after {
            return stop_by_hook(take(&mut run.messages), &mut run.log, &reason)
                .map(ControlFlow::Break);
        }
        if let Some(final_text) = run.observer.finish_after_tool_batch() {
            let message = Message {
                role: Role::Assistant,
                blocks: vec![Block::Text(final_text.into())],
            };
            append(
                &mut run.messages,
                &mut run.log,
                message,
                Some(&StopReason::EndTurn),
            )?;
            run.observer.on_message(
                run.messages.last().expect("recorded final message"),
                Some(&StopReason::EndTurn),
            );
            return Ok(ControlFlow::Break(Outcome {
                stop: StopReason::EndTurn,
                final_text: final_text.into(),
                messages: take(&mut run.messages),
            }));
        }
        let next = advance_turn(
            run.observer,
            &mut run.schedule,
            TurnEvent::Tools {
                final_answer: answer.is_some(),
            },
        )
        .await?;
        match next {
            TurnStep::Request { .. } => {
                run.after_tools = true;
                Ok(ControlFlow::Continue((next, None)))
            }
            TurnStep::Limit => Ok(ControlFlow::Continue((next, None))),
            TurnStep::CheckStop { .. } => {
                let answer = answer.ok_or_else(unexpected_turn_step)?;
                *final_text = answer.to_string();
                append(
                    &mut run.messages,
                    &mut run.log,
                    Message {
                        role: Role::Assistant,
                        blocks: vec![Block::Text(final_text.clone())],
                    },
                    Some(&StopReason::EndTurn),
                )?;
                Ok(ControlFlow::Continue((next, Some(answer))))
            }
            _ => Err(unexpected_turn_step()),
        }
    }
}
