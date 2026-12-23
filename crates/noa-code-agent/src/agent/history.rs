use std::sync::Arc;

use noa_code_core::{Block, Message, ModelError, Provider, Role, StopReason};

use super::Outcome;
use crate::{
    DEFERRED_TOOL_SKIPPED, MessageLog, ModelContext, Observer, StartHookOutputs, TOOL_HOOK_STOPPED,
    is_deferred,
};

pub(crate) const UNKNOWN_TOOL_OUTCOME: &str = "Interrupted tool call. The effects are unknown. \
    Inspect the workspace before retrying.";

pub(super) fn append(
    messages: &mut Vec<Message>,
    log: &mut Option<&mut dyn MessageLog>,
    message: Message,
    stop: Option<&StopReason>,
) -> Result<(), ModelError> {
    append_with_start_hooks(messages, log, message, stop, None)
}

pub(super) fn append_with_start_hooks(
    messages: &mut Vec<Message>,
    log: &mut Option<&mut dyn MessageLog>,
    message: Message,
    stop: Option<&StopReason>,
    outputs: Option<Arc<StartHookOutputs>>,
) -> Result<(), ModelError> {
    record(log, |log| match outputs {
        Some(outputs) => log.append_with_start_hook_outputs(&message, stop, outputs),
        None => log.append(&message, stop),
    })?;
    messages.push(message);
    Ok(())
}

pub struct QueuedInput {
    pub text: String,
    pub context: Vec<String>,
}

impl QueuedInput {
    pub fn plain(text: String) -> Self {
        Self {
            text,
            context: Vec::new(),
        }
    }
}

pub(super) fn append_queued_inputs(
    messages: &mut Vec<Message>,
    observer: &mut dyn Observer,
    log: &mut Option<&mut dyn MessageLog>,
    cwd: &std::path::Path,
) -> Result<(), ModelError> {
    while let Some(QueuedInput { text, context }) = observer.take_queued_input(cwd) {
        let mut blocks = vec![Block::Text(text.clone())];
        blocks.extend(context.into_iter().map(Block::ModelContext));
        let message = Message {
            role: Role::User,
            blocks,
        };
        record(log, |log| log.append_queued_input(&message, text))?;
        observer.on_queued_message(&message);
        messages.push(message);
    }
    Ok(())
}

pub(crate) fn append_hook_context(
    context: impl Into<ModelContext>,
    stop: Option<&StopReason>,
    messages: &mut Vec<Message>,
    observer: &mut dyn Observer,
    log: &mut Option<&mut dyn MessageLog>,
) -> Result<(), ModelError> {
    let context = context.into();
    if !context.text.is_empty() {
        let message = Message {
            role: Role::User,
            blocks: context.text.into_iter().map(Block::ModelContext).collect(),
        };
        append_with_start_hooks(messages, log, message, stop, context.start_hook_outputs)?;
        observer.on_message(messages.last().expect("recorded hook context"), stop);
    }
    Ok(())
}

pub(super) fn stop_by_hook(
    mut messages: Vec<Message>,
    log: &mut Option<&mut dyn MessageLog>,
    reason: &str,
) -> Result<Outcome, ModelError> {
    let stop = StopReason::Other(TOOL_HOOK_STOPPED.into());
    let final_text = format!("Operation stopped by hook: {reason}");
    append(
        &mut messages,
        log,
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text(final_text.clone())],
        },
        Some(&stop),
    )?;
    Ok(Outcome {
        stop,
        final_text,
        messages,
    })
}

pub const BUDGET_LIMIT_REACHED: &str = "Budget limit reached";

pub(super) fn stop_for_budget(
    messages: Vec<Message>,
    log: &mut Option<&mut dyn MessageLog>,
) -> Result<Outcome, ModelError> {
    record(log, |log| log.budget_exceeded())?;
    Ok(Outcome::budget_exceeded(messages))
}

pub(super) fn recover_tool_batch(
    messages: &mut Vec<Message>,
    after: usize,
    previous_stop: Option<&StopReason>,
    observer: &mut dyn Observer,
    log: &mut Option<&mut dyn MessageLog>,
) -> Result<(), ModelError> {
    let history = messages.get(after..).ok_or_else(|| {
        ModelError::Protocol("compaction boundary is beyond the conversation history".into())
    })?;
    let unanswered = history
        .last()
        .filter(|message| message.role == Role::Assistant)
        .into_iter()
        .flat_map(|message| &message.blocks)
        .filter_map(|block| match block {
            Block::ToolCall { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    if previous_stop == Some(&StopReason::ToolUse) && unanswered.is_empty() {
        return Err(ModelError::Protocol(
            "saved tool-use turn has no tool calls; start a fresh context with \
                 noa-code exec --resume <session.jsonl> --handoff \"<next task>\""
                .into(),
        ));
    }
    if !unanswered.is_empty() {
        let recovered = log
            .as_deref_mut()
            .and_then(MessageLog::take_pending_tool_results);
        let results = recovered.unwrap_or_else(|| missing_results(unanswered, previous_stop));
        record(log, |log| log.finish_tool_batch(&results))?;
        observer.on_message(&results, None);
        messages.push(results);
    }
    Ok(())
}

pub fn has_compaction_summary(message: &Message) -> bool {
    compaction_summary(message).is_some()
}

pub(super) fn compaction_summary(message: &Message) -> Option<&str> {
    if message.role != Role::Assistant {
        return None;
    }
    message.blocks.iter().rev().find_map(|block| match block {
        Block::Opaque {
            provider: Provider::Anthropic,
            raw,
        } if raw["type"] == "compaction" => raw["content"].as_str().filter(|text| !text.is_empty()),
        _ => None,
    })
}

pub(crate) fn record(
    log: &mut Option<&mut dyn MessageLog>,
    operation: impl FnOnce(&mut dyn MessageLog) -> std::io::Result<()>,
) -> Result<(), ModelError> {
    if let Some(log) = log {
        operation(*log).map_err(|e| ModelError::Protocol(format!("cannot save session: {e}")))?;
    }
    Ok(())
}

fn missing_results(unanswered: Vec<String>, stop: Option<&StopReason>) -> Message {
    let content = match stop {
        Some(StopReason::ToolUse) => UNKNOWN_TOOL_OUTCOME.to_owned(),
        Some(stop) if is_deferred(stop) => DEFERRED_TOOL_SKIPPED.to_owned(),
        Some(StopReason::Other(reason)) if reason == BUDGET_LIMIT_REACHED => {
            "Tool call was not started.".to_owned()
        }
        stop => format!(
            "Tool call not run: the reply that made it stopped ({}) instead of asking for tool use.",
            stop.as_ref().map_or_else(
                || "without a stop reason".to_owned(),
                |stop| format!("{stop:?}")
            )
        ),
    };
    let blocks = unanswered
        .into_iter()
        .map(|call_id| Block::ToolResult {
            call_id,
            content: content.clone(),
            parts: Vec::new(),
            is_error: true,
        })
        .collect();
    Message {
        role: Role::User,
        blocks,
    }
}

pub(super) fn context_exceeded_text(cause: &str) -> String {
    format!(
        "The conversation no longer fits in the model's context window ({cause}). \
        Its history is kept unchanged, but sending it again would fail the same way, so continue in a fresh context: \
        use /compact or /handoff in the REPL, or noa-code exec --resume <session.jsonl> --handoff [--session <new.jsonl>] \"<next task>\"."
    )
}

pub fn response_text(blocks: &[Block]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            Block::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}
