use std::borrow::Cow;
use std::ops::Range;

use noa_code_core::{Block, Message, ModelClient, ModelError, Request, Response, Tool};
use serde_json::json;

use super::{
    ContextCompaction, ContextSummary, GIT_STATUS_START, RESTORED_CONTEXT, count_compaction_input,
    excerpt, git_status_context, has_tool_call, needs_restored_context, recovery_range,
    restored_skills,
};
use crate::{
    AgentTurn, ClassifierContexts, Failure, Interrupt, MessageLog, Observer, RecordedUsage,
    RequestMetrics, ToolResultContext, TurnTools, append_hook_context, record,
};

pub(crate) struct TurnRequestResult {
    pub response: Result<Response, Failure>,
    pub usage: Option<RecordedUsage>,
}

impl AgentTurn<'_> {
    pub(crate) async fn send_turn_request<'tools>(
        &mut self,
        (candidates, offered): (&[&'tools dyn Tool], &mut TurnTools<'tools>),
        (messages, compaction, before, classifier_contexts): (
            &mut Vec<Message>,
            &mut Option<ContextCompaction>,
            Option<usize>,
            &ClassifierContexts,
        ),
        observer: &mut dyn Observer,
        log: &mut Option<&mut dyn MessageLog>,
        interrupt: Option<&Interrupt>,
    ) -> Result<Option<TurnRequestResult>, ModelError> {
        let pause = observer.pause_at_model_request();
        let mut metrics = RequestMetrics::default();
        let mut overflow: Option<(Failure, Range<usize>)> = None;
        let mut attempted_compaction = false;
        let forced = observer
            .tool_interceptor()
            .filter(|interceptor| interceptor.take_context_compaction_request())
            .and_then(|_| messages.iter().rposition(has_tool_call))
            .and_then(|end| recovery_range(messages, compaction.as_ref(), before, end));
        let ordinary = before.filter(|&before| {
            before > 0
                && compaction
                    .as_ref()
                    .is_none_or(|c| !c.contains(before) && c.has_new_messages(&(0..before)))
        });
        loop {
            if observer.budget_exhausted() || pause.as_ref().is_some_and(Interrupt::requested) {
                return Ok(None);
            }
            let tools = offered.specs.as_slice();
            let active_tools = &offered.available;
            let catalog = active_tools
                .iter()
                .find_map(|tool| tool.tool_search_catalog());
            if needs_restored_context(messages, compaction.as_ref())
                && !self
                    .restore_compacted_context(
                        messages,
                        compaction.as_ref(),
                        active_tools,
                        observer,
                        log,
                        interrupt,
                    )
                    .await?
            {
                return Ok(None);
            }
            let mut summary_indices = Vec::new();
            let projected =
                compaction
                    .as_ref()
                    .map_or(Cow::Borrowed(messages.as_slice()), |compaction| {
                        compaction.project_with_summaries(
                            messages,
                            0..messages.len(),
                            Some(&self.agent.cx.cwd),
                            Some(&mut summary_indices),
                        )
                    });
            observer
                .prepare_system_prompt(log.as_mut().map(|log| &mut **log as &mut dyn MessageLog))?;
            if let Some(context) = self.agent.missing_dynamic_context(&projected) {
                drop(projected);
                append_hook_context(vec![context], None, messages, observer, log)?;
                continue;
            }
            let projected = observer.project_request_messages(projected, tools, catalog);
            let system = self.agent.system_prompt();
            let request = Request {
                system: &system,
                tools,
                messages: &projected,
            };
            let overflow_range = overflow.as_ref().map(|(_, range)| range.clone());
            if !attempted_compaction
                && let Some(range) = overflow_range
                    .or_else(|| forced.clone())
                    .or_else(|| ordinary.map(|before| 0..before))
            {
                self.refresh_request_models(observer);
                let requires_local = self.active_client().requires_local_compaction();
                let handles_auto = requires_local || observer.handles_auto_compaction();
                let local = (overflow.is_some() || forced.is_some() || handles_auto)
                    .then(|| self.local_compaction_client())
                    .flatten();
                let threshold = local.as_ref().and_then(|local| local.trigger);
                let forced =
                    forced.is_some() && local.as_ref().is_none_or(|local| local.trigger.is_some());
                let recovering = overflow.is_some() || forced;
                let automatic = local.as_ref().is_some_and(|local| match local.trigger {
                    Some(_) => handles_auto,
                    None => overflow.is_some(),
                });
                if forced || automatic {
                    let client = local
                        .as_ref()
                        .map_or_else(|| self.active_client(), |local| local.client.as_ref());
                    let previous_tokens = self.latest_usage.as_ref().and_then(|usage| {
                        usage.input_tokens.map(|input| {
                            input.saturating_add(usage.output_tokens.unwrap_or_default())
                        })
                    });
                    let (tokens, retained_tokens) = if recovering {
                        (previous_tokens, None)
                    } else {
                        let observer = &mut *observer;
                        let request = &request;
                        let range = &range;
                        let messages = messages.as_slice();
                        let compaction = compaction.as_ref();
                        let cwd = &self.agent.cx.cwd;
                        let count = async move {
                            let tokens = count_compaction_input(client, request, catalog)
                                .await
                                .or(previous_tokens);
                            let retained = if requires_local
                                && threshold
                                    .zip(tokens)
                                    .is_some_and(|(limit, count)| count >= limit)
                            {
                                let retained = compaction.as_ref().map_or_else(
                                    || Cow::Borrowed(&messages[range.end..]),
                                    |summary| {
                                        summary.project_range(
                                            messages,
                                            range.end..messages.len(),
                                            Some(cwd),
                                        )
                                    },
                                );
                                let retained =
                                    observer.project_request_messages(retained, tools, catalog);
                                count_compaction_input(
                                    client,
                                    &Request {
                                        messages: &retained,
                                        ..*request
                                    },
                                    catalog,
                                )
                                .await
                            } else {
                                None
                            };
                            (tokens, retained)
                        };
                        match interrupt {
                            Some(token) => {
                                let Some(count) = token.until(count).await else {
                                    return Ok(None);
                                };
                                count
                            }
                            None => count.await,
                        }
                    };
                    if recovering
                        || threshold.is_some_and(|limit| {
                            tokens.is_some_and(|count| count >= limit)
                                && retained_tokens.is_none_or(|retained| retained < limit)
                        })
                    {
                        attempted_compaction = true;
                        if let Some(summary) = self
                            .summarize_automatically(
                                client,
                                (messages, compaction.as_ref(), range),
                                observer,
                                log,
                                interrupt,
                            )
                            .await?
                        {
                            let record_context = ContextCompaction::replace(None, summary.clone());
                            record(log, |journal| {
                                journal.record_automatic_compaction(&record_context)
                            })?;
                            self.latest_usage = None;
                            observer.on_auto_compaction(tokens);
                            observer
                                .after_auto_compaction_with_log(
                                    &summary.summary,
                                    interrupt,
                                    log.as_mut().map(|log| &mut **log as &mut dyn MessageLog),
                                )
                                .await;
                            *compaction =
                                Some(ContextCompaction::replace(compaction.as_ref(), summary));
                            append_hook_context(
                                observer.take_model_context(),
                                None,
                                messages,
                                observer,
                                log,
                            )?;
                            let abbreviate = self
                                .agent
                                .system_update
                                .read()
                                .expect("system prompt update")
                                .abbreviate_tool_descriptions;
                            *offered = TurnTools::new(candidates, abbreviate);
                            overflow = None;
                            continue;
                        }
                        if interrupt.is_some_and(Interrupt::requested) {
                            return Ok(None);
                        }
                    }
                }
            }
            if let Some((failure, _)) = overflow {
                return Ok(Some(TurnRequestResult {
                    response: Err(failure),
                    usage: metrics.recorded(self.active_model()),
                }));
            }
            if observer.budget_exhausted() {
                return Ok(None);
            }
            let recoverable = recovery_range(messages, compaction.as_ref(), before, messages.len());
            let tool_result_contexts =
                tool_result_contexts(classifier_contexts, messages, compaction.as_ref());
            observer.on_request_context_with_tool_search(
                &request,
                catalog,
                &summary_indices,
                recoverable.is_some(),
                &tool_result_contexts,
            );
            let send = self.send((&request, catalog, active_tools), observer, &mut metrics);
            let send = async {
                match &pause {
                    Some(pause) => pause.until(send).await,
                    None => Some(send.await),
                }
            };
            let response = if let Some(token) = interrupt {
                token.until(send).await.flatten()
            } else {
                send.await
            };
            let Some(response) = response else {
                return Ok(None);
            };
            let response = match response {
                Err(failure)
                    if !attempted_compaction
                        && matches!(failure.error, ModelError::ContextOverflow(_)) =>
                {
                    let handles_auto = observer.handles_auto_compaction()
                        || self.active_client().requires_local_compaction();
                    let range = if let Some(before) = ordinary.filter(|_| handles_auto) {
                        Some(0..before)
                    } else {
                        recoverable.filter(|_| {
                            self.local_compaction_client()
                                .is_some_and(|local| local.trigger.is_none())
                        })
                    };
                    if let Some(range) = range {
                        overflow = Some((failure, range));
                        continue;
                    }
                    Err(failure)
                }
                response => response,
            };
            return Ok(Some(TurnRequestResult {
                response,
                usage: metrics.recorded(self.active_model()),
            }));
        }
    }

    async fn restore_compacted_context(
        &self,
        messages: &mut Vec<Message>,
        compaction: Option<&ContextCompaction>,
        active_tools: &[&dyn Tool],
        observer: &mut dyn Observer,
        log: &mut Option<&mut dyn MessageLog>,
        interrupt: Option<&Interrupt>,
    ) -> Result<bool, ModelError> {
        let started_with_git_status = messages
            .iter()
            .find(|message| message.has_user_input())
            .is_some_and(|message| {
                message.blocks.iter().any(|block| match block {
                    Block::ModelContext(text) => text.starts_with(GIT_STATUS_START),
                    _ => false,
                })
            });
        let restore = async {
            let mut context = Vec::new();
            for tool in active_tools {
                context.extend(tool.context_after_compaction(&self.agent.cx).await);
            }
            if started_with_git_status
                && let Some(snapshot) = observer.git_status_snapshot(&self.agent.cx.cwd).await
            {
                context.push(git_status_context(snapshot));
            }
            context
        };
        let mut restored = match interrupt {
            Some(token) => {
                let Some(context) = token.until(restore).await else {
                    return Ok(false);
                };
                context
            }
            None => restore.await,
        };
        let skills = restored_skills(
            messages,
            log.as_deref().map_or(&[], MessageLog::recorded_task_inputs),
            compaction,
        );
        if !skills.is_empty() {
            restored.push(format!(
                "Instructions from skills already invoked in this session.\n\n{}",
                skills.join("\n\n"),
            ));
        }
        restored.extend(observer.running_background_task_context());
        for section in &mut restored {
            section.insert_str(0, RESTORED_CONTEXT);
            section.push_str("\n</compacted_context>");
        }
        append_hook_context(restored, None, messages, observer, log)?;
        Ok(true)
    }

    async fn summarize_automatically(
        &self,
        client: &dyn ModelClient,
        (messages, previous, range): (&[Message], Option<&ContextCompaction>, Range<usize>),
        observer: &mut dyn Observer,
        log: &mut Option<&mut dyn MessageLog>,
        interrupt: Option<&Interrupt>,
    ) -> Result<Option<ContextSummary>, ModelError> {
        let Some(focus) = observer.before_auto_compaction(interrupt).await else {
            return Ok(None);
        };
        let earlier = (range.start == 0)
            .then_some(previous)
            .flatten()
            .and_then(ContextCompaction::prefix)
            .filter(|(after, _)| *after < range.end);
        let (history, earlier_summary) = match earlier {
            Some((after, summary)) => (Cow::Borrowed(&messages[after..range.end]), summary),
            None => (
                previous.map_or_else(
                    || Cow::Borrowed(&messages[range.clone()]),
                    |context| context.project_range(messages, range.clone(), None),
                ),
                "",
            ),
        };
        let mut tasks = history
            .iter()
            .rev()
            .filter(|message| message.has_user_input())
            .take(20)
            .map(|message| crate::response_text(&message.blocks))
            .collect::<Vec<_>>();
        tasks.reverse();
        let earlier_requests = tasks
            .iter()
            .map(|task| excerpt(task, 1_200))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut usage = None;
        let work = self.agent.summarize_context_with(
            (self.active_model(), client),
            (earlier_summary, &earlier_requests, &history, &focus),
            observer,
            &mut usage,
        );
        let result = match interrupt {
            Some(token) => token.until(work).await,
            None => Some(work.await),
        };
        if let Some(usage) = usage {
            observer.record_request_usage(&usage).map_err(|error| {
                ModelError::Protocol(format!("cannot record compaction usage: {error}"))
            })?;
            record(log, |journal| journal.record_summary_usage(usage))?;
        }
        match result {
            Some(Ok(summary)) => {
                let summary = ContextSummary::new(range, summary, Some(messages.len()))
                    .map_err(|error| ModelError::Protocol(error.to_string()))?
                    .mark_automatic();
                Ok(Some(summary))
            }
            Some(Err(error)) => {
                observer.on_tool_notice(json!({
                    "type":"system","subtype":"informational","level":"warning",
                    "content":format!("Automatic compaction failed: {error}"),
                }));
                Ok(None)
            }
            None => Ok(None),
        }
    }
}

fn tool_result_contexts<'a>(
    classifier_contexts: &'a ClassifierContexts,
    messages: &'a [Message],
    compaction: Option<&ContextCompaction>,
) -> Vec<ToolResultContext<'a>> {
    classifier_contexts
        .iter()
        .filter(|&(&(index, _), _)| compaction.is_none_or(|compaction| !compaction.contains(index)))
        .filter_map(|(&(index, block), note)| {
            let Block::ToolResult {
                call_id,
                is_error: false,
                ..
            } = messages.get(index)?.blocks.get(block)?
            else {
                return None;
            };
            Some(ToolResultContext {
                tool_use_id: call_id,
                note,
            })
        })
        .collect()
}
