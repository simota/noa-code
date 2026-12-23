use std::borrow::Cow;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

use futures_util::stream::{FuturesUnordered, StreamExt};
use noa_code_core::{
    ApprovedPlan, Message, ModelError, PlanDraftCheckpoint, Tool, ToolDisposition, ToolOutput,
    ToolSpec,
};
use serde_json::Value;

use super::history::record;
use super::{Agent, advance_turn, unexpected_turn_step};
use crate::{
    BatchToolCall, ClassifierContexts, EndConversation, Interrupt, MessageLog, Observer,
    PermissionComment, ToolFeedback, ToolInterceptor, ToolInvocation, ToolPreparation,
    ToolRunMetadata, ToolRunObserver, TurnEvent, TurnSchedule, TurnStep, with_tool_use_id,
};

mod prepare;
mod results;

use prepare::{prepare_calls, resolve_missing_tools, tool_calls};
use results::batch_result;

struct ToolCall<'a> {
    id: &'a str,
    name: &'a str,
    input: Cow<'a, Value>,
    tool: Option<&'a dyn Tool>,
    preparation: ToolPreparation,
}

pub(super) struct ToolBatchResult {
    pub(super) message: Message,
    pub(super) calls: Vec<BatchToolCall>,
    pub(super) answer: Option<Value>,
    pub(super) approved_plan: Option<ApprovedPlan>,
    pub(super) stop_after: Option<String>,
    pub(super) conversation_ended: bool,
    pub(super) classifier_contexts: ClassifierContexts,
}

struct FinishedTool {
    output: ToolOutput,
    path: Option<PathBuf>,
    feedback: ToolFeedback,
    updated_input: Option<Value>,
    permission_comments: Vec<PermissionComment>,
}

impl FinishedTool {
    fn rejected(reason: impl Into<String>) -> Self {
        Self {
            output: ToolOutput::rejected(reason),
            path: None,
            feedback: ToolFeedback::default(),
            updated_input: None,
            permission_comments: Vec::new(),
        }
    }
}

impl Agent {
    pub(super) async fn run_tools(
        &self,
        (messages, resuming, result_message): (&[Message], bool, usize),
        specs: &[ToolSpec],
        tools: &[&dyn Tool],
        interrupt: Option<&Interrupt>,
        (observer, schedule): (&mut dyn Observer, &mut TurnSchedule),
        log: &mut Option<&mut dyn MessageLog>,
    ) -> Result<Option<ToolBatchResult>, ModelError> {
        let mut calls = tool_calls(
            messages.last().expect("recorded tool-call message"),
            specs,
            tools,
        );
        if !calls.is_empty()
            && let Some(interceptor) = observer.tool_interceptor()
        {
            interceptor.check_tool_batch()?;
        }
        for call in &calls {
            observer.on_tool_call(call.name, &call.input);
        }
        let resolved = resolve_missing_tools(&calls, observer, resuming, interrupt).await;
        for (index, tool) in &resolved {
            calls[*index].tool = Some(tool.as_ref());
        }
        let batch_size = calls.len();
        let exclusive_flags: Vec<_> = calls
            .iter()
            .map(|call| batch_size > 1 && call.tool.is_some_and(Tool::must_be_called_alone))
            .collect();
        let expected_exclusive = exclusive_flags.iter().position(|alone| *alone);
        let TurnStep::PrepareTools { exclusive } =
            advance_turn(observer, schedule, TurnEvent::PrepareTools(exclusive_flags)).await?
        else {
            return Err(unexpected_turn_step());
        };
        if exclusive != expected_exclusive {
            return Err(unexpected_turn_step());
        }
        let exclusive = exclusive.map(|index| calls[index].name);
        if exclusive.is_none() {
            prepare_calls(&mut calls, observer, interrupt, batch_size).await;
        }
        let single = calls.len() == 1;
        let can_defer = log.as_deref().is_some_and(MessageLog::can_defer_tools);
        for call in &mut calls {
            let preparation = &mut call.preparation;
            if resuming && preparation.rejection.is_none() && !preparation.approved {
                preparation.deferred = true;
            }
            if !preparation.deferred || interrupt.is_some_and(Interrupt::requested) {
                continue;
            }
            if single && can_defer {
                record(log, |log| log.defer_tool_batch())?;
                return Ok(None);
            }
            if single {
                preparation.rejection =
                    Some("A deferred tool call requires a saved session.".into());
            } else {
                observer.on_tool_notice(serde_json::json!({
                    "type":"system","subtype":"informational","level":"warning",
                    "content":"PreToolUse defer was ignored because several tools were called together."
                }));
            }
        }
        let mut included = HashSet::new();
        let mut outputs = Vec::with_capacity(calls.len());
        let serial_flags: Vec<_> = calls
            .iter()
            .map(|call| {
                exclusive.is_some() || call.tool.is_some_and(Tool::requires_serial_execution)
            })
            .collect();
        let serial = exclusive.is_none() && serial_flags.iter().any(|flag| *flag);
        let groups: Vec<_> = serial_flags
            .chunk_by(|left, right| !left && !right)
            .map(<[_]>::len)
            .collect();
        let dispatch = if serial && groups.iter().any(|size| *size > 1) {
            TurnEvent::DispatchToolGroups(groups.clone())
        } else {
            TurnEvent::DispatchTools { serial }
        };
        let mut step = advance_turn(observer, schedule, dispatch).await?;
        let mut next_group = 0;
        let observe_run = observer.tool_run_observer();
        loop {
            let interceptor = observer.tool_interceptor();
            match step {
                TurnStep::RunTool(index)
                    if (serial || exclusive.is_some())
                        && groups.get(next_group) == Some(&1)
                        && index == outputs.len()
                        && index < batch_size =>
                {
                    let call = &calls[index];
                    record(log, |log| log.dispatch_tools(&[index]))?;
                    let output = if let Some(transition) = exclusive {
                        FinishedTool::rejected(format!(
                            "{} must be called alone. No tools in this batch ran.",
                            transition
                        ))
                    } else {
                        let mut checkpoint = |draft: &str| {
                            log.as_deref_mut()
                                .map_or(Ok(()), |log| log.record_plan_draft(draft))
                        };
                        self.call(
                            call,
                            batch_size,
                            interrupt,
                            Some(&mut checkpoint),
                            interceptor,
                            observe_run,
                        )
                        .await
                    };
                    let (finished, original) = self.result_with_instructions(
                        output,
                        call,
                        interceptor,
                        messages,
                        &mut included,
                    );
                    record(log, |log| {
                        observer.checkpoint_tool_state(call.name, log)?;
                        log.record_tool_result_with_context(
                            (result_message, index),
                            &finished.output,
                            finished.feedback.classifier_context.as_ref(),
                        )
                    })?;
                    outputs.push((index, finished, original));
                }
                TurnStep::RunToolsTogether | TurnStep::RunToolGroup { .. } => {
                    let (start, end) = match step {
                        TurnStep::RunToolsTogether
                            if outputs.is_empty() && exclusive.is_none() && !serial =>
                        {
                            (0, batch_size)
                        }
                        TurnStep::RunToolGroup { start, end }
                            if serial
                                && start == outputs.len()
                                && end <= batch_size
                                && start + 1 < end
                                && groups.get(next_group) == Some(&(end - start)) =>
                        {
                            (start, end)
                        }
                        _ => return Err(unexpected_turn_step()),
                    };
                    record(log, |log| {
                        log.dispatch_tools(&(start..end).collect::<Vec<_>>())
                    })?;
                    let mut pending: FuturesUnordered<_> = (start..end)
                        .map(|index| {
                            let call = &calls[index];
                            async move {
                                (
                                    index,
                                    self.call(
                                        call,
                                        batch_size,
                                        interrupt,
                                        None,
                                        interceptor,
                                        observe_run,
                                    )
                                    .await,
                                )
                            }
                        })
                        .collect();
                    while let Some((index, output)) = pending.next().await {
                        let (finished, original) = self.result_with_instructions(
                            output,
                            &calls[index],
                            interceptor,
                            messages,
                            &mut included,
                        );
                        record(log, |log| {
                            observer.checkpoint_tool_state(calls[index].name, log)?;
                            log.record_tool_result_with_context(
                                (result_message, index),
                                &finished.output,
                                finished.feedback.classifier_context.as_ref(),
                            )
                        })?;
                        outputs.push((index, finished, original));
                    }
                    outputs[start..].sort_unstable_by_key(|(index, _, _)| *index);
                }
                TurnStep::ToolsDispatched if outputs.len() == batch_size => break,
                _ => return Err(unexpected_turn_step()),
            }
            next_group += 1;
            step = advance_turn(observer, schedule, TurnEvent::ToolGroupComplete).await?;
        }
        Ok(Some(batch_result(calls, outputs, observer, result_message)))
    }

    async fn call(
        &self,
        call: &ToolCall<'_>,
        batch_size: usize,
        interrupt: Option<&Interrupt>,
        checkpoint: Option<&mut PlanDraftCheckpoint<'_>>,
        interceptor: Option<&dyn ToolInterceptor>,
        observe_run: Option<ToolRunObserver>,
    ) -> FinishedTool {
        let interceptor = interceptor.filter(|_| call.name != EndConversation::NAME);
        if call.preparation.interrupt_turn
            && let Some(rejection) = &call.preparation.rejection
        {
            if let Some(interrupt) = interrupt {
                interrupt.request();
            }
            return FinishedTool::rejected(rejection);
        }
        if interrupt.is_some_and(Interrupt::requested) {
            return FinishedTool::rejected(
                "Tool call skipped because the user interrupted the turn.",
            );
        }
        if let Some(rejection) = &call.preparation.rejection {
            return FinishedTool::rejected(rejection);
        }
        match call.tool {
            Some(tool) if !tool.available() => {
                FinishedTool::rejected("Tool unavailable under the active permission mode.")
            }
            Some(tool) => {
                let spec = interceptor.map(|_| tool.spec());
                let invocation = || ToolInvocation {
                    id: call.id,
                    spec: spec.as_ref().expect("tool interceptor invocation"),
                    input: &call.input,
                    batch_size,
                };
                let run = async {
                    match checkpoint {
                        Some(checkpoint) => {
                            tool.run_serial(
                                call.input.as_ref().clone(),
                                &self.cx,
                                self.file_instructions.is_some(),
                                checkpoint,
                            )
                            .await
                        }
                        None if self.file_instructions.is_some() => {
                            tool.run_with_file_access(call.input.as_ref().clone(), &self.cx)
                                .await
                        }
                        None => (tool.run(call.input.as_ref().clone(), &self.cx).await, None),
                    }
                };
                let run = async {
                    match interceptor {
                        Some(interceptor) => {
                            interceptor
                                .run(invocation(), &call.preparation, interrupt, Box::pin(run))
                                .await
                        }
                        None => {
                            let (output, path) = run.await;
                            (output, path, ToolRunMetadata::default())
                        }
                    }
                };
                let run = async {
                    if let Some(observe) = observe_run {
                        observe(Box::pin(run)).await
                    } else {
                        run.await
                    }
                };
                let run = Box::pin(with_tool_use_id(call.id, run));
                let started = Instant::now();
                let (output, path, metadata) =
                    if let Some(interrupt) = interrupt.filter(|_| tool.interruptible()) {
                        let Some(result) = interrupt.until(run).await else {
                            return FinishedTool::rejected(
                                "Tool interrupted. It may have partially run.",
                            );
                        };
                        result
                    } else {
                        run.await
                    };
                if metadata.interrupt_turn
                    && let Some(interrupt) = interrupt
                {
                    interrupt.request();
                }
                let feedback = if let Some(interceptor) = interceptor
                    && matches!(output.disposition, ToolDisposition::Completed(_))
                    && !interrupt.is_some_and(Interrupt::requested)
                {
                    interceptor
                        .complete(
                            ToolInvocation {
                                input: metadata.updated_input.as_ref().unwrap_or(&call.input),
                                ..invocation()
                            },
                            &output,
                            started
                                .elapsed()
                                .saturating_sub(metadata.permission_duration),
                            interrupt,
                        )
                        .await
                } else {
                    ToolFeedback::default()
                };
                FinishedTool {
                    output,
                    path,
                    feedback,
                    updated_input: metadata.updated_input,
                    permission_comments: metadata.permission_comments,
                }
            }
            None => FinishedTool::rejected(format!("unknown tool: {}", call.name)),
        }
    }
}
