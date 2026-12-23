use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use noa_code_core::{
    FileLineChanges, Message, PlanUpdate, Role, StopReason, TokenUsage, ToolOutput,
};
use serde_json::Value;

use super::{
    Checkpoint, JournalToolBatch, Record, Storage, conversation_ended_record, file_identity,
    instruction_refresh_record, model_reply_record, plan_approval_record, tool_batch_record,
    with_line_changes,
};
use crate::{
    AutoCompactionBoundary, ClassifierContextNote, ClassifierContexts, ContextCompaction,
    MessageLog, RecordedUsage, SessionJournal, SessionLogPosition, StartHookOutputs,
    session::tools::{ToolBatch, dispatch_record, result_record, results_complete_record},
    session::{GoalEvaluation, TaskInput},
};

impl MessageLog for SessionJournal {
    fn recorded_task_inputs(&self) -> &[Option<TaskInput>] {
        self.task_inputs()
    }

    fn tool_result_directory(&self) -> Option<PathBuf> {
        self.path().map(noa_code_core::tool_results::for_transcript)
    }

    fn record_mcp_skill_manifests(&mut self, manifests: Vec<Value>) -> io::Result<()> {
        Self::record_mcp_skill_manifests(self, manifests)
    }

    fn clear_goal(&mut self) -> io::Result<()> {
        self.set_goal(None)
    }

    fn record_goal_evaluation(
        &mut self,
        after: usize,
        evaluation: &GoalEvaluation,
    ) -> io::Result<()> {
        SessionJournal::record_goal_evaluation(self, after, evaluation)
    }

    fn record_peer_idle_notice(&mut self, after: usize, notice: &str) -> io::Result<()> {
        SessionJournal::record_peer_idle_notice(self, after, notice)
    }

    fn append_queued_input(&mut self, message: &Message, text: String) -> io::Result<()> {
        self.set_next_task(Some(TaskInput {
            text,
            findings: None,
            handoff: None,
            checkpoint: None,
            message_uuid: None,
            turn_effort: None,
            invoked_skills: Vec::new(),
        }));
        self.append(message, None)
    }

    fn append_turn_context(&mut self, message: &Message) -> io::Result<()> {
        self.append_message(message, None, true, None)
    }

    fn session_log_position(&self) -> io::Result<Option<SessionLogPosition>> {
        let Storage::File(file, path) = &self.storage else {
            return Ok(None);
        };
        let file = &file.lock().file;
        Ok(Some(SessionLogPosition {
            path: std::path::absolute(path)?,
            identity: file_identity(file)?,
            offset: file.metadata()?.len(),
        }))
    }

    fn budget_exceeded(&mut self) -> io::Result<()> {
        self.checkpoint(Checkpoint::BudgetExceeded)
    }

    fn pause_turn(&mut self, remaining_model_requests: usize) -> io::Result<()> {
        self.pause_before_request(remaining_model_requests, false)
    }

    fn pause_turn_after_tools(&mut self, remaining_model_requests: usize) -> io::Result<()> {
        self.pause_before_request(remaining_model_requests, true)
    }

    fn paused_turn_requests(&self) -> Option<usize> {
        self.context.remaining_model_requests
    }

    fn paused_after_tools(&self) -> bool {
        self.context.paused_after_tools
    }

    fn append(&mut self, message: &Message, stop: Option<&StopReason>) -> io::Result<()> {
        self.append_message(message, stop, false, None)
    }

    fn start_hook_outputs(&self) -> Option<&StartHookOutputs> {
        Some(&self.context.start_hook_outputs)
    }

    fn append_with_start_hook_outputs(
        &mut self,
        message: &Message,
        stop: Option<&StopReason>,
        outputs: Arc<StartHookOutputs>,
    ) -> io::Result<()> {
        self.append_message(message, stop, false, Some(outputs))
    }

    fn begin_tool_batch(&mut self, message: &Message) -> io::Result<()> {
        self.record(Record::ToolBatch, || tool_batch_record(message))?;
        self.track_tool_batch();
        if message.role == Role::Assistant {
            self.context.replies.push(Default::default());
        }
        Ok(())
    }

    fn record_model_reply(
        &mut self,
        message: &Message,
        stop: &StopReason,
        usage: TokenUsage,
        boundary: Option<AutoCompactionBoundary>,
    ) -> io::Result<()> {
        self.record_metered_reply(
            message,
            stop,
            RecordedUsage {
                tokens: usage,
                ..RecordedUsage::default()
            },
            boundary,
        )
    }

    fn record_metered_reply(
        &mut self,
        message: &Message,
        stop: &StopReason,
        usage: RecordedUsage,
        boundary: Option<AutoCompactionBoundary>,
    ) -> io::Result<()> {
        self.record(
            Record::ModelReply(stop.clone(), usage.clone(), boundary),
            || model_reply_record(message, stop, &usage, boundary),
        )?;
        if *stop == StopReason::ToolUse {
            self.track_tool_batch();
        }
        self.context.usage = (usage.tokens != TokenUsage::default()).then(|| usage.tokens.clone());
        self.context.remaining_model_requests = None;
        self.context.paused_after_tools = false;
        self.context.replies.push((&usage).into());
        self.context.prompt_cache.record(&usage, boundary.is_some());
        if boundary.is_some() {
            self.context.advisor_pairing_rejected = false;
        }
        if usage != RecordedUsage::default() {
            self.context.recorded_usage.push(usage);
        }
        Ok(())
    }

    fn dispatch_tools(&mut self, indices: &[usize]) -> io::Result<()> {
        match &mut self.storage {
            Storage::Memory(records) => records.push(Record::ToolDispatch(indices.to_vec())),
            Storage::File(file, _) => file.write(&dispatch_record(indices))?,
            Storage::Detached { .. } => {}
        }
        Ok(())
    }

    fn can_defer_tools(&self) -> bool {
        self.is_saved()
    }

    fn defer_tool_batch(&mut self) -> io::Result<()> {
        self.record(
            Record::ToolDeferred,
            || serde_json::json!({"tool_deferred":true}),
        )
    }

    fn record_tool_result(&mut self, index: usize, output: &ToolOutput) -> io::Result<()> {
        self.record_tool_result_with_context((0, index), output, None)
    }

    fn record_tool_result_with_context(
        &mut self,
        position @ (_, index): (usize, usize),
        output: &ToolOutput,
        context: Option<&ClassifierContextNote>,
    ) -> io::Result<()> {
        let update = output
            .plan_update
            .as_deref()
            .filter(|update| !matches!(update, PlanUpdate::Reset(_)));
        let context = context.filter(|_| !output.is_error);
        let text = context.map(|note| note.text.as_str());
        let line_changes = output.line_changes;
        self.record(
            Record::ToolResult(
                index,
                update.cloned(),
                text.map(str::to_owned),
                line_changes,
            ),
            || {
                with_line_changes(
                    result_record(
                        index,
                        &output.content,
                        output.is_error,
                        update,
                        &output.parts,
                        text,
                    ),
                    line_changes,
                )
            },
        )?;
        if line_changes != FileLineChanges::default() {
            self.context.line_changes.accumulate(line_changes);
            self.context.turn_line_changes.accumulate(line_changes);
            *self.live_line_changes.lock().expect("session line changes") =
                self.context.line_changes;
        }
        if let Some(context) = context {
            self.context
                .classifier_contexts
                .insert(position, context.clone());
        }
        if let Some(update) = update {
            self.permission_mode = self.context.apply_plan_update(update);
        }
        Ok(())
    }

    fn classifier_contexts(&self) -> Option<&ClassifierContexts> {
        Some(&self.context.classifier_contexts)
    }

    fn record_plan_draft(&mut self, draft: &str) -> io::Result<()> {
        self.checkpoint(Checkpoint::PlanDraft(draft.to_owned()))?;
        self.context.plan_draft = Some(draft.to_owned());
        self.context.approved_plan = None;
        self.permission_mode = Some("plan".into());
        Ok(())
    }

    fn take_pending_tool_results(&mut self) -> Option<Message> {
        let JournalToolBatch::Tracked { pending_recovery } = &mut self.tool_batch else {
            return None;
        };
        pending_recovery.take().map(ToolBatch::into_results)
    }

    fn context_compaction(&self) -> Option<&ContextCompaction> {
        self.compaction()
    }

    fn record_automatic_compaction(&mut self, context: &ContextCompaction) -> io::Result<()> {
        self.add_summary(context.latest_summary().clone())
    }

    fn record_instruction_refresh(
        &mut self,
        system: &str,
        range: std::ops::Range<usize>,
    ) -> io::Result<()> {
        self.record(
            Record::InstructionRefresh(system.to_owned(), range.clone()),
            || instruction_refresh_record(system, &range),
        )?;
        self.context.instruction_range = Some(range);
        self.context.system_prompt_unrecorded = false;
        Ok(())
    }

    fn system_prompt_unrecorded(&self) -> bool {
        self.context.system_prompt_unrecorded
    }

    fn record_summary_usage(&mut self, usage: RecordedUsage) -> io::Result<()> {
        self.record_request_usage(usage)
    }

    fn context_usage(&self) -> Option<TokenUsage> {
        self.context.usage.clone()
    }

    fn finish_tool_batch(&mut self, message: &Message) -> io::Result<()> {
        if matches!(self.tool_batch, JournalToolBatch::Inactive) {
            return self.append(message, None);
        }
        self.record(Record::ToolResultsComplete, results_complete_record)?;
        self.tool_batch = JournalToolBatch::Inactive;
        Ok(())
    }

    fn finish_ended_conversation(&mut self, _: &Message) -> io::Result<()> {
        self.record(Record::ConversationEnded, conversation_ended_record)?;
        self.tool_batch = JournalToolBatch::Inactive;
        Ok(())
    }

    fn finish_tool_batch_with_approval(
        &mut self,
        _: &Message,
        context: &ContextCompaction,
        permission_mode: &str,
    ) -> io::Result<()> {
        self.record(
            Record::PlanApproved(context.clone(), permission_mode.to_owned()),
            || plan_approval_record(context, permission_mode),
        )?;
        self.tool_batch = JournalToolBatch::Inactive;
        self.context.compaction = Some(context.clone());
        self.context.prompt_cache.awaiting_rebuild = true;
        self.context.start_hook_outputs = Arc::default();
        self.context.usage = None;
        self.context.approve_plan(context.summary());
        self.permission_mode = Some(permission_mode.to_owned());
        Ok(())
    }
}
