use std::ops::ControlFlow;

use noa_code_core::{Block, Message, ModelError, StopReason, ToolContext};

use super::history::{BUDGET_LIMIT_REACHED, recover_tool_batch, response_text, stop_for_budget};
use super::{AgentTurn, Outcome, TurnTools, advance_turn, unexpected_turn_step};
use crate::{
    ClassifierContexts, ContextCompaction, Interrupt, MessageLog, Observer, StopFailure,
    TOOL_DEFERRED_UNAVAILABLE, TurnEvent, TurnSchedule, TurnStep, end_conversation,
    is_conversation_ended,
};

mod deferred;
mod request;
mod stop;
mod tool_batch;

use deferred::{DeferredResume, DeferredStop};

impl AgentTurn<'_> {
    pub fn context(&self) -> &ToolContext {
        &self.agent.cx
    }

    pub async fn run_from_blocks(
        &mut self,
        task: Option<Vec<Block>>,
        mut messages: Vec<Message>,
        previous_stop: Option<StopReason>,
        observer: &mut dyn Observer,
        mut log: Option<&mut dyn MessageLog>,
    ) -> Result<Outcome, ModelError> {
        let agent = self.agent;
        if previous_stop.as_ref().is_some_and(is_conversation_ended) {
            return Ok(end_conversation::outcome(messages));
        }
        if let Some(log) = log.as_deref() {
            self.latest_usage = log.context_usage();
        }
        let compaction = log
            .as_deref()
            .and_then(MessageLog::context_compaction)
            .cloned();
        let classifier_contexts = log
            .as_deref()
            .and_then(MessageLog::classifier_contexts)
            .cloned()
            .unwrap_or_default();
        let after = compaction.as_ref().map_or(0, ContextCompaction::after);
        if after > messages.len() {
            return Err(ModelError::Protocol(
                "compaction boundary is beyond the conversation history".into(),
            ));
        }
        let interrupt = observer.interrupt();
        let pause = observer.pause_at_model_request();
        let resuming_without_prompt = task.is_none() && previous_stop == Some(StopReason::Continue);
        let after_tools =
            resuming_without_prompt && log.as_deref().is_some_and(MessageLog::paused_after_tools);
        if previous_stop == Some(StopReason::ContextExceeded) {
            return Ok(Outcome::context_exceeded(
                messages,
                "in an earlier turn; nothing was sent",
            ));
        }
        let DeferredResume {
            skip: skip_deferred,
            resume: resume_deferred,
            dropped_tool,
            mut restored_tool,
        } = match self
            .resume_deferred(
                &messages,
                previous_stop.as_ref(),
                task.is_none(),
                observer,
                interrupt.as_ref(),
            )
            .await?
        {
            ControlFlow::Continue(deferred) => deferred,
            ControlFlow::Break(DeferredStop::Interrupted) => {
                return Ok(Outcome::interrupted(messages));
            }
            ControlFlow::Break(DeferredStop::Unavailable(name)) => {
                return Ok(Outcome {
                    stop: StopReason::Other(TOOL_DEFERRED_UNAVAILABLE.into()),
                    final_text: format!("{name} isn't available, so its deferred call didn't run."),
                    messages,
                });
            }
        };
        if let Some(stop) = previous_stop.clone()
            && !matches!(stop, StopReason::Continue | StopReason::ToolUse)
            && task.is_none()
            && !resume_deferred
            && !skip_deferred
            && dropped_tool.is_none()
        {
            if matches!(&stop, StopReason::Other(reason) if reason == BUDGET_LIMIT_REACHED) {
                return Ok(Outcome::budget_exceeded(messages));
            }
            return Ok(Outcome {
                stop,
                final_text: messages
                    .last()
                    .map_or_else(String::new, |message| response_text(&message.blocks)),
                messages,
            });
        }
        if !resume_deferred {
            recover_tool_batch(
                &mut messages,
                after,
                previous_stop.as_ref(),
                observer,
                &mut log,
            )?;
        }
        if let Some(call) = dropped_tool {
            if task.is_none() {
                return Ok(Outcome {
                    stop: StopReason::Other(TOOL_DEFERRED_UNAVAILABLE.into()),
                    final_text: String::new(),
                    messages,
                });
            }
            observer
                .on_deferred_tool_dropped(&call, &agent.cx.cwd)
                .map_err(|error| {
                    ModelError::Protocol(format!("cannot report deferred tool: {error}"))
                })?;
        }
        if let Some(blocks) = task {
            let git_snapshot = if messages.is_empty() {
                let snapshot = observer.git_status_snapshot(&agent.cx.cwd);
                match interrupt.as_ref() {
                    Some(token) => {
                        let Some(snapshot) = token.until(snapshot).await else {
                            return Ok(Outcome::interrupted(messages));
                        };
                        snapshot
                    }
                    None => snapshot.await,
                }
            } else {
                None
            };
            agent.append_prompt(
                (blocks, git_snapshot),
                &mut messages,
                previous_stop.as_ref(),
                None,
                observer,
                &mut log,
            )?;
        } else if messages.is_empty() {
            return Err(ModelError::Protocol("empty session: provide a task".into()));
        }
        let compact_before = messages.iter().rposition(Message::has_user_input);
        let remaining_model_requests = if resuming_without_prompt {
            log.as_deref()
                .and_then(MessageLog::paused_turn_requests)
                .map_or(agent.max_turns, |remaining| agent.max_turns.min(remaining))
        } else {
            agent.max_turns
        };
        let mut schedule = TurnSchedule::default();
        let mut next = advance_turn(
            observer,
            &mut schedule,
            TurnEvent::Start {
                max_rounds: remaining_model_requests,
                resuming: resume_deferred,
            },
        )
        .await?;
        let mut run = TurnRun {
            observer,
            log,
            messages,
            compaction,
            classifier_contexts,
            after,
            compact_before,
            interrupt,
            pause,
            schedule,
            after_tools,
            remaining_model_requests,
        };
        loop {
            let resuming = match next {
                TurnStep::Request { resuming } => resuming,
                TurnStep::Limit => break,
                _ => return Err(unexpected_turn_step()),
            };
            if run.observer.budget_exhausted() {
                return if resuming {
                    Ok(Outcome::budget_exceeded(run.messages))
                } else {
                    stop_for_budget(run.messages, &mut run.log)
                };
            }
            self.prepare_request(&mut run, resuming).await?;
            let mut request_tools = run.observer.request_tools();
            if let Some(restored_tool) = restored_tool.take() {
                let name = restored_tool.spec().name;
                if !request_tools.iter().any(|tool| tool.spec().name == name) {
                    request_tools.push(restored_tool);
                }
            }
            let candidates: Vec<_> = agent
                .tools
                .iter()
                .chain(&request_tools)
                .map(Box::as_ref)
                .collect();
            let abbreviate = agent
                .system_update
                .read()
                .expect("system prompt update")
                .abbreviate_tool_descriptions;
            let mut tools = TurnTools::new(&candidates, abbreviate);
            let (stop, mut final_text) = if resuming {
                (StopReason::ToolUse, String::new())
            } else {
                match self
                    .request_reply(&mut run, &candidates, &mut tools)
                    .await?
                {
                    ControlFlow::Continue(reply) => reply,
                    ControlFlow::Break(outcome) => return Ok(outcome),
                }
            };
            run.after_tools = false;
            next = advance_turn(run.observer, &mut run.schedule, TurnEvent::Model(stop)).await?;
            let answer = match next {
                TurnStep::Request { .. } | TurnStep::Limit => continue,
                TurnStep::CheckStop { .. } => None,
                TurnStep::RunTools => {
                    match self
                        .run_tool_batch(&mut run, &tools, resuming, &mut final_text)
                        .await?
                    {
                        ControlFlow::Continue((step, answer)) => {
                            next = step;
                            match answer {
                                Some(answer) => Some(answer),
                                None => continue,
                            }
                        }
                        ControlFlow::Break(outcome) => return Ok(outcome),
                    }
                }
                TurnStep::Stop(StopReason::ContextExceeded) => {
                    run.observer
                        .on_stop_failure(StopFailure::ContextLimit, run.interrupt.as_ref())
                        .await;
                    let mut outcome =
                        Outcome::context_exceeded(run.messages, "while the model replied");
                    if !final_text.is_empty() {
                        outcome.final_text = format!("{final_text}\n\n{}", outcome.final_text);
                    }
                    return Ok(outcome);
                }
                TurnStep::Stop(stop) => {
                    if stop == StopReason::MaxTokens {
                        run.observer
                            .on_stop_failure(StopFailure::MaxTokens, run.interrupt.as_ref())
                            .await;
                    }
                    return Ok(Outcome {
                        stop,
                        final_text,
                        messages: run.messages,
                    });
                }
                _ => return Err(unexpected_turn_step()),
            };
            match self.check_stop(&mut run, next, answer, final_text).await? {
                ControlFlow::Continue(step) => next = step,
                ControlFlow::Break(outcome) => return Ok(outcome),
            }
        }
        Ok(Outcome {
            stop: StopReason::Other(format!("stopped after {} turns", agent.max_turns)),
            final_text: String::new(),
            messages: run.messages,
        })
    }
}

struct TurnRun<'o, 'l> {
    observer: &'o mut dyn Observer,
    log: Option<&'l mut dyn MessageLog>,
    messages: Vec<Message>,
    compaction: Option<ContextCompaction>,
    classifier_contexts: ClassifierContexts,
    after: usize,
    compact_before: Option<usize>,
    interrupt: Option<Interrupt>,
    pause: Option<Interrupt>,
    schedule: TurnSchedule,
    after_tools: bool,
    remaining_model_requests: usize,
}
