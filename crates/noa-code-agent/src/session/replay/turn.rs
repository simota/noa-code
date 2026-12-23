use std::io::{self};
use std::sync::Arc;

use noa_code_core::{Block, FileLineChanges, Role, StopReason};
use serde_json::Value;

use super::ReplayState;
use crate::{
    RecordedUsage, has_compaction_summary,
    session::{
        PromptContext, ReplyMetadata, ReviewBaseline, TaskInput, ToolBatch, decode_context_usage,
        decode_message, decode_request_metrics, decode_stop, invalid, legacy_turn_context,
        take_field,
    },
};

impl ReplayState {
    pub(super) fn turn_state(&mut self, record: &mut Value) -> io::Result<bool> {
        if record["turn_paused"] == true {
            if self.messages.is_empty()
                || self.stop == Some(StopReason::ToolUse)
                || self.stop.as_ref().is_some_and(crate::is_conversation_ended)
            {
                return Err(invalid("session paused outside a resumable model request"));
            }
            self.context.remaining_model_requests = Some(
                record["remaining_model_requests"]
                    .as_u64()
                    .and_then(|value| usize::try_from(value).ok())
                    .filter(|value| *value > 0)
                    .ok_or_else(|| invalid("invalid paused turn request limit"))?,
            );
            self.context.paused_after_tools = record["after_tools"] == true;
            self.stop = Some(StopReason::Continue);
        } else if record["interrupted"] == true {
            if self.stop == Some(StopReason::ToolUse) {
                return Err(invalid("session interrupted before recording tool results"));
            }
            self.stop = Some(StopReason::Interrupted);
            self.sigterm_transcript_millis = record["sigterm_transcript_millis"].as_u64();
        } else if record["context_exceeded"] == true {
            self.stop = Some(StopReason::ContextExceeded);
        } else if record["budget_exceeded"] == true {
            self.stop = Some(StopReason::Other(crate::BUDGET_LIMIT_REACHED.into()));
        } else if let Some(report) = record["completed_report"].as_str() {
            if self.stop != Some(StopReason::EndTurn) {
                return Err(invalid("session reported completion before an end turn"));
            }
            self.completed_report = Some(report.into());
        } else if let Some(rejected) = record.get_mut("rejected_completion") {
            if self.stop != Some(StopReason::EndTurn) {
                return Err(invalid("session rejected completion before an end turn"));
            }
            self.stop = Some(StopReason::Other(take_field(rejected, "reason")?));
            self.rejected_report = Some(take_field(rejected, "report")?);
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    pub(super) fn message(
        &mut self,
        record: &mut Value,
        bytes: usize,
        completed_turn: bool,
    ) -> io::Result<()> {
        let message = record.get_mut("message").map(Value::take);
        let message = decode_message(message.unwrap_or_default())?;
        let turn_context = match record
            .get("turn_context")
            .or_else(|| record.get("background_notification"))
        {
            Some(Value::Bool(true))
                if message.has_user_text()
                    && record.get("task_input").is_none()
                    && record.get("turn_model").is_none() =>
            {
                true
            }
            Some(_) => return Err(invalid("invalid turn context")),
            None => {
                !completed_turn
                    && record.get("task_input").is_none()
                    && message.has_user_text()
                    && legacy_turn_context(&message.blocks, self.stop.as_ref())
            }
        };
        if bytes == 0 && !message.has_user_input() {
            return Err(invalid(
                "conversation rewind must continue with a user prompt",
            ));
        }
        self.stop = decode_stop(&record["stop"])?;
        if self.stop.as_ref().is_some_and(crate::is_deferred) {
            return Err(invalid("deferred calls require a tool batch checkpoint"));
        }
        let boundary = record.get("compact_boundary");
        if let Some(boundary) = boundary {
            let valid = boundary["trigger"] == "auto"
                && boundary
                    .get("pre_tokens")
                    .is_some_and(|tokens| tokens.is_null() || tokens.as_u64().is_some())
                && has_compaction_summary(&message);
            if !valid {
                return Err(invalid("invalid automatic compaction boundary"));
            }
            self.context.usage = None;
            self.context.start_hook_outputs = Arc::default();
            self.context.prompt_cache.awaiting_rebuild = true;
            self.context.advisor_pairing_rejected = false;
        }
        let mut reply = ReplyMetadata::default();
        if let Some(usage) = record.get("model_usage") {
            if message.role != Role::Assistant {
                return Err(invalid("model usage requires an assistant message"));
            }
            self.context.usage = (!usage.is_null())
                .then(|| decode_context_usage(usage))
                .transpose()?;
            let metrics = decode_request_metrics(
                record.get("request_metrics"),
                self.context.usage.clone().unwrap_or_default(),
            )?;
            reply = ReplyMetadata::from(&metrics);
            self.context
                .prompt_cache
                .record(&metrics, boundary.is_some());
            if metrics != RecordedUsage::default() {
                self.context.recorded_usage.push(metrics);
            }
        }
        if message.role == Role::Assistant {
            self.context.replies.push(reply);
        }
        if let Some(tracked) = record.get("tracked_tool_batch") {
            if *tracked != true || self.stop != Some(StopReason::ToolUse) {
                return Err(invalid("invalid tracked session tool batch"));
            }
            self.pending_tools = Some(ToolBatch::new(&message)?);
        }
        if message.has_user_input() {
            self.prompt_contexts
                .push(PromptContext::capture(&self.context));
            self.context.turn_line_changes = FileLineChanges::default();
            self.review_baseline = record
                .get_mut("review_baseline")
                .map(|v| ReviewBaseline::decode(v.take()))
                .transpose()?;
            let input = record
                .get_mut("task_input")
                .map(|value| TaskInput::decode(value.take()))
                .transpose()?;
            if let Some(reference) = input.as_ref().and_then(TaskInput::file_checkpoint) {
                self.context.file_checkpoints.push(reference);
            }
            if !turn_context {
                self.context.turn_model = match record.get_mut("turn_model").map(Value::take) {
                    None | Some(Value::Null) => None,
                    Some(Value::String(model)) => Some(model),
                    _ => return Err(invalid("invalid recorded turn model")),
                };
                self.context.turn_effort = input.as_ref().and_then(|task| task.turn_effort.clone());
            }
            self.task_inputs.push(input);
        }
        if let Some(outputs) = record.get_mut("start_hook_outputs").map(Value::take) {
            if message.role != Role::User
                || !message
                    .blocks
                    .iter()
                    .any(|block| matches!(block, Block::ModelContext(_)))
            {
                return Err(invalid("start hook output record requires model context"));
            }
            self.context.start_hook_outputs = Arc::new(serde_json::from_value(outputs)?);
        }
        self.messages.push(message);
        Ok(())
    }
}
