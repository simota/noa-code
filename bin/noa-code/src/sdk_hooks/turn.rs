use std::sync::Arc;

use noa_code_agent::{BatchToolCall, HookFeedback, HookResponse, Interrupt, StopCheck};
use noa_code_core::{Block, Message};
use serde_json::{Value, json};

use super::callback::{Answer, Callback};
use super::concurrent::until_interrupted;
use super::output::{configured_hook_output, event, hook_context, nonempty_string};
use super::tool_dispatch::{ToolHookAnswer, ToolHookSource};
use super::tool_hooks::ToolHooks;
use super::tool_input::sdk_tool_input;
use super::{POST_BATCH, STOP, STOP_FAILURE, SUBAGENT_STOP, TEAMMATE_IDLE};
use crate::configured_hooks::ConfiguredHook;
use crate::print_output::canonical_tool;

pub(crate) fn before_stop<'a>(
    hooks: Option<&'a ToolHooks>,
    check: StopCheck<'a>,
    interrupt: Option<&'a Interrupt>,
) -> HookResponse<'a> {
    Box::pin(async move {
        match hooks {
            Some(hooks) => hooks.before_stop(check, interrupt).await,
            None => HookFeedback::default(),
        }
    })
}

impl ToolHooks {
    pub(super) async fn invoke_turn_hooks<'a>(
        &self,
        event_name: &'static str,
        matcher: &str,
        callbacks: impl Iterator<Item = &'a Callback>,
        input: &Value,
        interrupt: Option<&Interrupt>,
    ) -> Vec<ToolHookAnswer> {
        let commands = async {
            let encoded: Arc<str> = format!("{input}\n").into();
            futures_util::future::join_all(self.directories.turn_hooks(event_name, matcher).map(
                |hook| {
                    let encoded = encoded.clone();
                    async move {
                        match configured_hook_output(
                            &self.session.cwd,
                            !self.session.print && self.session.host.is_none(),
                            &hook,
                            encoded,
                            event_name,
                        )
                        .await?
                        {
                            Ok(output) => Some(ToolHookAnswer::Output(output, ToolHookSource::default())),
                            Err(_) if event_name == STOP_FAILURE => None,
                            Err(error) => {
                                let detail =
                                    format!("{event_name} {} hook failed: {error}", hook.kind());
                                if matches!(event_name, STOP | SUBAGENT_STOP)
                                    && matches!(hook, ConfiguredHook::Remote(_))
                                    && hook.blocks_on_failure()
                                {
                                    return Some(ToolHookAnswer::Output(
                                        json!({"decision":"block","reason":detail,"systemMessage":detail}),
                                        ToolHookSource::default(),
                                    ));
                                }
                                Some(ToolHookAnswer::Warning {
                                    notice: event("warning", detail.clone()),
                                    block: (event_name == POST_BATCH && hook.blocks_on_failure())
                                        .then_some(detail),
                                })
                            }
                        }
                    }
                },
            ))
            .await
        };
        let (commands, callbacks) = tokio::join!(
            until_interrupted(interrupt, commands),
            self.invoke_sdk_callbacks(callbacks, input, None, interrupt),
        );
        let Some(commands) = commands else {
            return Vec::new();
        };
        let mut answers: Vec<_> = commands.into_iter().flatten().collect();
        match callbacks {
            Ok(Some(callbacks)) => answers.extend(callbacks.into_iter().filter_map(|(callback, answer)| match answer {
                Answer::Output(output) => Some(ToolHookAnswer::Output(output, ToolHookSource {
                    live_sdk: true,
                    ..ToolHookSource::default()
                })),
                Answer::Failed => {
                    let (notice, detail) = callback.failure(event_name);
                    Some(ToolHookAnswer::Warning {
                        notice,
                        block: (event_name == POST_BATCH && callback.block_on_failure).then(|| format!(
                            "[callback]: failed; blocking because onFailure is \"block\". {detail}"
                        )),
                    })
                }
                Answer::TimedOut if event_name == POST_BATCH && callback.block_on_failure => {
                    let detail = format!("{event_name} hook callback timed out after {}ms", callback.timeout.as_millis());
                    Some(ToolHookAnswer::Warning { notice: event("warning", detail.clone()), block: Some(detail) })
                }
                Answer::TimedOut => None,
            })),
            Ok(None) => return Vec::new(),
            Err(_) => answers.push(ToolHookAnswer::Warning {
                notice: event("warning", format!("{event_name} could not collect hook results")),
                block: None,
            }),
        }
        answers
    }

    pub(crate) async fn before_stop(
        &self,
        check: StopCheck<'_>,
        interrupt: Option<&Interrupt>,
    ) -> HookFeedback {
        let (event_name, callbacks) = if self.agent_id.is_some() {
            (SUBAGENT_STOP, &self.hooks.subagent_stop)
        } else {
            (STOP, &self.hooks.stop)
        };
        let kind = self.session.agent_type.as_deref().unwrap_or("");
        let callbacks: Vec<_> = callbacks
            .iter()
            .filter(|callback| callback.matches(kind))
            .collect();
        let mut feedback = HookFeedback::default();
        if callbacks.is_empty()
            && self
                .directories
                .turn_hooks(event_name, kind)
                .next()
                .is_none()
        {
            return feedback;
        }
        let mut input = self.base_input(event_name);
        if let Some(path) = &self.parent_transcript {
            input["agent_transcript_path"] = input["transcript_path"].take();
            input["transcript_path"] = json!(path.to_string_lossy());
        }
        input["stop_hook_active"] = json!(check.active);
        input["last_assistant_message"] = json!(check.last_assistant_message);
        input["background_tasks"] = json!(self.session.background.hook_tasks());
        input["session_crons"] = json!(self.session.background.schedules().hook_jobs());
        let answers = self
            .invoke_turn_hooks(event_name, kind, callbacks.into_iter(), &input, interrupt)
            .await;
        for answer in answers {
            match answer {
                ToolHookAnswer::Output(output, _) if output["async"] != true => {
                    if let Some(message) = output["systemMessage"]
                        .as_str()
                        .filter(|message| !message.is_empty())
                    {
                        feedback
                            .notices
                            .push(event("notice", format!("{event_name} says: {message}")));
                    }
                    if output["continue"] == false {
                        feedback.stop_after.get_or_insert_with(|| {
                            output["stopReason"]
                                .as_str()
                                .unwrap_or("Hook requested stop")
                                .to_owned()
                        });
                    }
                    if output["decision"] == "block"
                        && let Some(reason) = output["reason"]
                            .as_str()
                            .filter(|reason| !reason.trim().is_empty())
                    {
                        feedback.context.push(hook_context(
                            &format!("{event_name} hook blocking reason"),
                            reason,
                        ));
                    }
                    if let Some(context) = output["hookSpecificOutput"]["additionalContext"]
                        .as_str()
                        .filter(|context| !context.trim().is_empty())
                    {
                        feedback.context.push(hook_context(
                            &format!("{event_name} hook feedback"),
                            context,
                        ));
                    }
                }
                ToolHookAnswer::Warning { notice, .. } => feedback.notices.push(notice),
                ToolHookAnswer::Output(_, _) => (),
            }
        }
        let cap = self.session.stop_hook_cap;
        if feedback.stop_after.is_some() {
            feedback.context.clear();
        } else if cap != 0 && check.consecutive >= cap && !feedback.context.is_empty() {
            feedback.context.clear();
            feedback.notices.push(event(
                "warning",
                format!("{event_name} hook continuation limit reached ({cap})."),
            ));
        }
        feedback
    }

    pub(crate) async fn before_teammate_idle(
        &self,
        name: &str,
        feedback: &mut HookFeedback,
        interrupt: Option<&Interrupt>,
    ) {
        let callbacks = if self.directories.hooks_disabled() {
            &[]
        } else {
            &*self.hooks.teammate_idle
        };
        if callbacks.is_empty() && !self.directories.has_turn_hooks(TEAMMATE_IDLE) {
            return;
        }
        let mut input = self.base_input(TEAMMATE_IDLE);
        input["teammate_name"] = json!(name);
        let prefix: String = self.session.session_id.chars().take(8).collect();
        input["team_name"] = json!(format!("session-{prefix}"));
        let answers = self
            .invoke_turn_hooks(TEAMMATE_IDLE, "", callbacks.iter(), &input, interrupt)
            .await;
        let mut force_idle = false;
        for answer in answers {
            match answer {
                ToolHookAnswer::Output(output, _) if output["async"] != true => {
                    if let Some(message) = nonempty_string(&output["systemMessage"]) {
                        feedback
                            .notices
                            .push(event("notice", format!("{TEAMMATE_IDLE} says: {message}")));
                    }
                    if output["continue"] == false {
                        force_idle = true;
                        if let Some(reason) = nonempty_string(&output["stopReason"]) {
                            feedback
                                .end_context
                                .push(hook_context("TeammateIdle hook stop reason", reason));
                        }
                    } else if output["decision"] == "block"
                        && let Some(reason) = nonempty_string(&output["reason"])
                    {
                        feedback
                            .context
                            .push(hook_context("TeammateIdle hook blocking reason", reason));
                    }
                }
                ToolHookAnswer::Warning { notice, .. } => feedback.notices.push(notice),
                ToolHookAnswer::Output(_, _) => (),
            }
        }
        if force_idle {
            feedback.context.clear();
        }
    }

    pub(super) async fn complete_tool_batch(
        &self,
        calls: &[BatchToolCall],
        results: &Message,
        interrupt: Option<&Interrupt>,
    ) -> HookFeedback {
        let tool_calls: Vec<_> = calls
            .iter()
            .zip(&results.blocks)
            .map(|(call, block)| {
                let Block::ToolResult { content, .. } = block else {
                    unreachable!("completed tool result");
                };
                let name = canonical_tool(&call.name);
                json!({
                    "tool_name":name,
                    "tool_use_id":call.id,
                    "tool_input":sdk_tool_input(name, &call.input, &self.session.cwd),
                    "tool_response":content,
                })
            })
            .collect();
        let mut input = self.base_input(POST_BATCH);
        input["tool_calls"] = json!(tool_calls);
        let mut feedback = HookFeedback::default();
        let answers = self
            .invoke_turn_hooks(
                POST_BATCH,
                "",
                self.hooks.post_batch.iter(),
                &input,
                interrupt,
            )
            .await;
        for answer in answers {
            match answer {
                ToolHookAnswer::Output(output, _) if output["async"] != true => {
                    if let Some(context) = output["hookSpecificOutput"]["additionalContext"]
                        .as_str()
                        .filter(|context| !context.is_empty())
                    {
                        feedback
                            .context
                            .push(hook_context("PostToolBatch hook context", context));
                    }
                    if let Some(message) = output["systemMessage"]
                        .as_str()
                        .filter(|message| !message.is_empty())
                    {
                        feedback
                            .notices
                            .push(event("notice", format!("{POST_BATCH} says: {message}")));
                    }
                    let reason = if output["continue"] == false {
                        Some(
                            nonempty_string(&output["stopReason"])
                                .or_else(|| nonempty_string(&output["reason"]))
                                .unwrap_or("PostToolBatch requested a stop"),
                        )
                    } else if output["decision"] == "block" {
                        Some(
                            nonempty_string(&output["reason"])
                                .unwrap_or("PostToolBatch blocked the next model request"),
                        )
                    } else {
                        None
                    };
                    if let Some(reason) = reason {
                        feedback.stop_after.get_or_insert_with(|| reason.to_owned());
                    }
                }
                ToolHookAnswer::Warning { notice, block } => {
                    if let Some(reason) = block {
                        feedback.stop_after.get_or_insert(reason);
                    }
                    feedback.notices.push(notice);
                }
                ToolHookAnswer::Output(_, _) => (),
            }
        }
        if let Some(reason) = &feedback.stop_after {
            feedback.notices.push(event(
                "warning",
                format!("{POST_BATCH} stopped the turn: {reason}"),
            ));
        }
        feedback
    }
}
