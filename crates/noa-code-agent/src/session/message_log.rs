use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

use noa_code_core::{Message, StopReason, TokenUsage, ToolOutput};
use serde_json::{Value, json};

use super::{
    GoalEvaluation, ReviewBaseline, Session, SessionLogPosition, TaskInput, encode_message,
    encode_stop,
};
use crate::{
    AutoCompactionBoundary, ClassifierContextNote, ClassifierContexts, ContextCompaction,
    MessageLog, RecordedUsage, StartHookOutputs,
};

impl MessageLog for Session {
    fn recorded_task_inputs(&self) -> &[Option<TaskInput>] {
        self.journal.task_inputs()
    }

    fn tool_result_directory(&self) -> Option<PathBuf> {
        self.journal.tool_result_directory()
    }

    fn record_goal_evaluation(
        &mut self,
        after: usize,
        evaluation: &GoalEvaluation,
    ) -> io::Result<()> {
        self.journal.record_goal_evaluation(after, evaluation)
    }

    fn record_peer_idle_notice(&mut self, after: usize, notice: &str) -> io::Result<()> {
        self.journal.record_peer_idle_notice(after, notice)
    }

    fn start_hook_outputs(&self) -> Option<&StartHookOutputs> {
        self.journal.start_hook_outputs()
    }

    fn append_with_start_hook_outputs(
        &mut self,
        message: &Message,
        stop: Option<&StopReason>,
        outputs: Arc<StartHookOutputs>,
    ) -> io::Result<()> {
        if message.has_user_input() {
            self.journal.set_review_baseline(None);
        }
        self.journal
            .append_with_start_hook_outputs(message, stop, outputs)
    }

    fn append_queued_input(&mut self, message: &Message, text: String) -> io::Result<()> {
        self.journal.append_queued_input(message, text)
    }

    fn append_turn_context(&mut self, message: &Message) -> io::Result<()> {
        self.journal.append_turn_context(message)
    }

    fn session_log_position(&self) -> io::Result<Option<SessionLogPosition>> {
        self.journal.session_log_position()
    }

    fn budget_exceeded(&mut self) -> io::Result<()> {
        self.journal.budget_exceeded()
    }

    fn pause_turn(&mut self, remaining_model_requests: usize) -> io::Result<()> {
        self.journal.pause_turn(remaining_model_requests)
    }

    fn pause_turn_after_tools(&mut self, remaining_model_requests: usize) -> io::Result<()> {
        self.journal
            .pause_turn_after_tools(remaining_model_requests)
    }

    fn paused_turn_requests(&self) -> Option<usize> {
        self.journal.paused_turn_requests()
    }

    fn paused_after_tools(&self) -> bool {
        self.journal.paused_after_tools()
    }

    fn can_defer_tools(&self) -> bool {
        self.journal.can_defer_tools()
    }

    fn defer_tool_batch(&mut self) -> io::Result<()> {
        self.journal.defer_tool_batch()
    }

    fn append(&mut self, message: &Message, stop: Option<&StopReason>) -> io::Result<()> {
        if message.has_user_input() {
            self.journal.set_review_baseline(None);
        }
        self.journal.append(message, stop)
    }

    fn begin_tool_batch(&mut self, message: &Message) -> io::Result<()> {
        self.journal.begin_tool_batch(message)
    }

    fn record_model_reply(
        &mut self,
        message: &Message,
        stop: &StopReason,
        usage: TokenUsage,
        boundary: Option<AutoCompactionBoundary>,
    ) -> io::Result<()> {
        self.journal
            .record_model_reply(message, stop, usage, boundary)
    }

    fn record_metered_reply(
        &mut self,
        message: &Message,
        stop: &StopReason,
        usage: RecordedUsage,
        boundary: Option<AutoCompactionBoundary>,
    ) -> io::Result<()> {
        self.journal
            .record_metered_reply(message, stop, usage, boundary)
    }

    fn dispatch_tools(&mut self, indices: &[usize]) -> io::Result<()> {
        self.journal.dispatch_tools(indices)
    }

    fn record_tool_result(&mut self, index: usize, output: &ToolOutput) -> io::Result<()> {
        self.record_tool_result_with_context((0, index), output, None)
    }

    fn record_tool_result_with_context(
        &mut self,
        position: (usize, usize),
        output: &ToolOutput,
        context: Option<&ClassifierContextNote>,
    ) -> io::Result<()> {
        self.journal
            .record_tool_result_with_context(position, output, context)?;
        if let Some(mode) = self.journal.permission_mode() {
            self.config.permissions = mode.to_owned();
        }
        Ok(())
    }

    fn classifier_contexts(&self) -> Option<&ClassifierContexts> {
        self.journal.classifier_contexts()
    }

    fn record_plan_draft(&mut self, draft: &str) -> io::Result<()> {
        self.journal.record_plan_draft(draft)?;
        self.config.permissions = "plan".into();
        Ok(())
    }

    fn take_pending_tool_results(&mut self) -> Option<Message> {
        self.journal.take_pending_tool_results()
    }

    fn context_compaction(&self) -> Option<&ContextCompaction> {
        self.journal.compaction()
    }

    fn record_automatic_compaction(&mut self, context: &ContextCompaction) -> io::Result<()> {
        self.journal.record_automatic_compaction(context)
    }

    fn record_instruction_refresh(
        &mut self,
        system: &str,
        range: std::ops::Range<usize>,
    ) -> io::Result<()> {
        self.journal.record_instruction_refresh(system, range)?;
        self.config.system = system.to_owned();
        Ok(())
    }

    fn system_prompt_unrecorded(&self) -> bool {
        self.journal.system_prompt_unrecorded()
    }

    fn record_summary_usage(&mut self, usage: RecordedUsage) -> io::Result<()> {
        self.journal.record_request_usage(usage)
    }

    fn context_usage(&self) -> Option<TokenUsage> {
        self.journal.context().usage.clone()
    }

    fn finish_tool_batch(&mut self, message: &Message) -> io::Result<()> {
        self.journal.finish_tool_batch(message)
    }

    fn finish_ended_conversation(&mut self, message: &Message) -> io::Result<()> {
        self.journal.finish_ended_conversation(message)
    }

    fn finish_tool_batch_with_approval(
        &mut self,
        message: &Message,
        context: &ContextCompaction,
        permission_mode: &str,
    ) -> io::Result<()> {
        self.journal
            .finish_tool_batch_with_approval(message, context, permission_mode)?;
        self.config.permissions = permission_mode.to_owned();
        Ok(())
    }
}

pub(super) fn message_record(
    message: &Message,
    stop: Option<&StopReason>,
    baseline: Option<&ReviewBaseline>,
) -> Value {
    let mut record = json!({"message": encode_message(message), "stop": stop.map(encode_stop)});
    if let Some(baseline) = baseline {
        record["review_baseline"] = baseline.encode();
    }
    record
}

pub(super) fn interrupted_record() -> Value {
    json!({"interrupted":true})
}

pub(super) fn completed_record(report: &str) -> Value {
    json!({"completed_report":report})
}

pub(super) fn context_exceeded_record() -> Value {
    json!({"context_exceeded":true})
}

pub(super) fn model_selection_record(model: &str, effort: &str) -> Value {
    serde_json::json!({"model_selection":{"model":model,"effort":effort}})
}

pub(super) fn working_model_selection_record(
    model: &str,
    effort: &str,
    turn_effort: Option<&str>,
) -> Value {
    let mut record = model_selection_record(model, effort);
    record["model_selection"]["turn_effort"] = json!(turn_effort);
    record
}

pub(super) fn color_record(color: Option<&str>) -> Value {
    json!({"session_color": color})
}

pub(super) fn git_branch_record(branch: Option<&str>) -> Value {
    json!({"git_branch": branch})
}

pub(super) fn write(file: &mut File, value: &Value) -> io::Result<()> {
    let mut record = serde_json::to_vec(value)?;
    record.push(b'\n');
    file.write_all(&record)?;
    file.sync_data()
}

pub(super) fn write_record(out: &mut impl Write, value: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    out.write_all(b"\n")
}
