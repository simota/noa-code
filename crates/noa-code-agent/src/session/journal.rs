use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use noa_code_core::file_lock::FileLock;
use noa_code_core::{FileLineChanges, Message, Role, StopReason};
use serde_json::Value;

use super::tools::ToolBatch;

use super::{PromptContext, ReviewBaseline, SessionContext, TaskInput, invalid};
use crate::StartHookOutputs;

mod compaction;
mod gc;
mod message_log;
mod metadata;
mod recorders;
mod records;
mod rewind;
mod save;
mod selection;
mod state;
mod storage;
mod timing;
mod workspace;
pub use recorders::UsageRecorder;
use recorders::{PromptHistory, WorkspaceHistory, added_workspace_record, recalled_prompts_record};
use records::{
    Checkpoint, Record, conversation_ended_record, input_record, instruction_refresh_record,
    model_reply_record, permission_record, plan_approval_record, request_usage_record,
    title_record, tool_batch_record, with_line_changes,
};
pub(super) use records::{advisor_pairing_record, directory_record, name_record, worktree_record};
use rewind::Rewind;
pub use storage::SessionLogPosition;
pub(super) use storage::file_identity;
use storage::{JournalFile, JournalWriter, Storage};
use timing::SessionTiming;
pub use timing::{SessionTimeRecorder, SessionTimer, session_time_transcript};
pub(super) use timing::{read_session_time, session_time_record};

pub struct SessionJournal {
    timing: Option<SessionTiming>,
    storage: Storage,
    usage: UsageRecorder,
    prompt_history: Arc<Mutex<PromptHistory>>,
    workspace_history: Arc<Mutex<WorkspaceHistory>>,
    review_baseline: Option<ReviewBaseline>,
    tool_batch: JournalToolBatch,
    task_inputs: Vec<Option<TaskInput>>,
    prompt_contexts: Vec<PromptContext>,
    next_task: Option<TaskInput>,
    next_turn_model: Option<String>,
    pending_rewind: Option<Rewind>,
    pending_permission: Option<String>,
    name: Option<String>,
    context: SessionContext,
    live_line_changes: Arc<Mutex<FileLineChanges>>,
    permission_mode: Option<String>,
}

enum JournalToolBatch {
    Inactive,
    Tracked { pending_recovery: Option<ToolBatch> },
}

impl Default for SessionJournal {
    fn default() -> Self {
        Self {
            timing: None,
            storage: Storage::Memory(Vec::new()),
            usage: UsageRecorder::default(),
            prompt_history: Arc::default(),
            workspace_history: Arc::default(),
            review_baseline: None,
            tool_batch: JournalToolBatch::Inactive,
            task_inputs: Vec::new(),
            prompt_contexts: Vec::new(),
            next_task: None,
            next_turn_model: None,
            pending_rewind: None,
            pending_permission: None,
            name: None,
            context: SessionContext::default(),
            live_line_changes: Arc::default(),
            permission_mode: None,
        }
    }
}

impl SessionJournal {
    fn append_message(
        &mut self,
        message: &Message,
        stop: Option<&StopReason>,
        turn_context: bool,
        start_hook_outputs: Option<Arc<StartHookOutputs>>,
    ) -> io::Result<()> {
        self.write_pending_permission()?;
        let user = message.has_user_input();
        let prompt = user && !turn_context;
        let baseline = self.review_baseline.as_ref().filter(|_| user);
        let turn_model = self.next_turn_model.as_deref().filter(|_| prompt);
        match &mut self.storage {
            Storage::Memory(records) => {
                if user && let Some(rewind) = self.pending_rewind.take() {
                    records.push(Record::Rewound(rewind));
                }
                records.push(Record::Message {
                    stop: stop.cloned(),
                    baseline: baseline.cloned(),
                    turn_model: turn_model.map(str::to_owned),
                    turn_context,
                    start_hook_outputs: start_hook_outputs.clone(),
                });
            }
            Storage::File(file, _) => {
                let input = input_record(
                    message,
                    stop,
                    baseline,
                    self.next_task.as_ref().filter(|_| prompt),
                    turn_model,
                    turn_context,
                    start_hook_outputs.as_deref(),
                );
                let record = match self.pending_rewind.as_ref().filter(|_| user) {
                    Some(rewind) => rewind.continue_with(input),
                    None => input,
                };
                file.write(&record)?;
            }
            Storage::Detached { .. } => {}
        }
        if user {
            self.context.remaining_model_requests = None;
            self.context.paused_after_tools = false;
            self.pending_rewind = None;
            let task = if prompt { self.next_task.take() } else { None };
            if let Some(reference) = task.as_ref().and_then(TaskInput::file_checkpoint) {
                self.context.file_checkpoints.push(reference);
            }
            let mut history = self.prompt_history.lock().expect("prompt history");
            if prompt {
                self.context.turn_model = self.next_turn_model.take();
                self.context.turn_effort = task.as_ref().and_then(|task| task.turn_effort.clone());
                history.turn_effort_update = None;
            }
            self.task_inputs.push(task);
            history.after = self.task_inputs.len();
            self.prompt_contexts
                .push(PromptContext::capture(&self.context));
            self.context.turn_line_changes = FileLineChanges::default();
        }
        if message.role == Role::Assistant {
            self.context.replies.push(Default::default());
        }
        if let Some(outputs) = start_hook_outputs {
            self.context.start_hook_outputs = outputs;
        }
        Ok(())
    }

    fn pause_before_request(&mut self, remaining: usize, after_tools: bool) -> io::Result<()> {
        self.checkpoint(Checkpoint::TurnPaused {
            remaining,
            after_tools,
        })?;
        self.context.remaining_model_requests = Some(remaining);
        self.context.paused_after_tools = after_tools;
        Ok(())
    }

    pub fn with_unrecorded_system_prompt(unrecorded: bool) -> Self {
        Self {
            context: SessionContext {
                system_prompt_unrecorded: unrecorded,
                ..SessionContext::default()
            },
            ..Self::default()
        }
    }

    pub fn set_code_mode(&mut self, enabled: bool) {
        self.context.code_mode = enabled;
    }

    fn track_tool_batch(&mut self) {
        if matches!(self.tool_batch, JournalToolBatch::Inactive) {
            self.tool_batch = JournalToolBatch::Tracked {
                pending_recovery: None,
            };
        }
    }

    pub(super) fn from_file(
        file: (FileLock, PathBuf),
        review_baseline: Option<ReviewBaseline>,
        pending_tools: Option<ToolBatch>,
        messages: &[Message],
    ) -> Self {
        let task_inputs: Vec<_> = messages
            .iter()
            .filter(|message| message.has_user_input())
            .map(|_| None)
            .collect();
        let context = SessionContext {
            replies: messages
                .iter()
                .filter(|message| message.role == Role::Assistant)
                .map(|_| Default::default())
                .collect(),
            ..SessionContext::default()
        };
        let prompt_contexts = task_inputs
            .iter()
            .map(|_| PromptContext::capture(&context))
            .collect();
        Self::from_replay(
            Some(file),
            review_baseline,
            pending_tools,
            task_inputs,
            None,
            context,
            prompt_contexts,
        )
    }

    pub(super) fn from_replay(
        file: Option<(FileLock, PathBuf)>,
        review_baseline: Option<ReviewBaseline>,
        pending_tools: Option<ToolBatch>,
        task_inputs: Vec<Option<TaskInput>>,
        name: Option<String>,
        context: SessionContext,
        prompt_contexts: Vec<PromptContext>,
    ) -> Self {
        let mut name = name;
        let file = file.map(|(file, path)| (JournalFile::new(file, name.take()), path));
        let usage = UsageRecorder::new(file.as_ref().map(|(file, _)| file.clone()));
        let prompt_history = Arc::new(Mutex::new(PromptHistory {
            file: file.as_ref().map(|(file, _)| Arc::downgrade(&file.0)),
            after: task_inputs.len(),
            recalled: context.recalled_prompts.clone(),
            turn_effort_update: None,
        }));
        let workspace_history = Arc::new(Mutex::new(WorkspaceHistory {
            file: file.as_ref().map(|(file, _)| Arc::downgrade(&file.0)),
            added: BTreeSet::new(),
        }));
        Self {
            timing: None,
            storage: file.map_or(
                Storage::Detached {
                    archived: Vec::new(),
                    source_identity: None,
                },
                |(file, path)| Storage::File(file, path),
            ),
            usage,
            prompt_history,
            workspace_history,
            review_baseline,
            tool_batch: match pending_tools {
                Some(batch) => JournalToolBatch::Tracked {
                    pending_recovery: Some(batch),
                },
                None => JournalToolBatch::Inactive,
            },
            task_inputs,
            prompt_contexts,
            next_task: None,
            next_turn_model: None,
            pending_rewind: None,
            pending_permission: None,
            name,
            live_line_changes: Arc::new(Mutex::new(context.line_changes)),
            context,
            permission_mode: None,
        }
    }

    pub fn saved_header(&mut self) -> io::Result<Option<Vec<u8>>> {
        let Storage::File(file, _) = &mut self.storage else {
            return Ok(None);
        };
        let mut file = file.lock();
        file.file.rewind()?;
        let mut header = Vec::new();
        BufReader::new(&mut *file.file).read_until(b'\n', &mut header)?;
        if header.last() != Some(&b'\n') {
            return Err(invalid("empty or incomplete session header"));
        }
        Ok(Some(header))
    }

    pub fn is_saved(&self) -> bool {
        self.path().is_some()
    }

    pub fn path(&self) -> Option<&Path> {
        match &self.storage {
            Storage::File(_, path) => Some(path),
            _ => None,
        }
    }

    pub fn storage_identity(&self) -> io::Result<Option<String>> {
        let Storage::File(file, _) = &self.storage else {
            return Ok(None);
        };
        file_identity(&file.lock().file).map(Some)
    }

    pub fn source_identity(&self) -> Option<&str> {
        match &self.storage {
            Storage::Detached {
                source_identity, ..
            } => source_identity.as_deref(),
            _ => None,
        }
    }

    pub(super) fn remember_detached_source(&mut self, source: &File) {
        let Storage::Detached {
            source_identity, ..
        } = &mut self.storage
        else {
            unreachable!("only a detached journal has a read-only source");
        };
        *source_identity = file_identity(source).ok();
    }

    pub fn complete(&mut self, report: &str) -> io::Result<()> {
        self.checkpoint(Checkpoint::Completed(report.to_owned()))
    }

    pub fn interrupt(&mut self) -> io::Result<()> {
        self.checkpoint(Checkpoint::Interrupted)
    }

    pub fn reject_completion(&mut self, reason: &str, report: &str) -> io::Result<()> {
        self.checkpoint(Checkpoint::Rejected {
            reason: reason.to_owned(),
            report: report.to_owned(),
        })
    }

    pub fn context_exceeded(&mut self) -> io::Result<()> {
        self.checkpoint(Checkpoint::ContextExceeded)
    }

    fn checkpoint(&mut self, checkpoint: Checkpoint) -> io::Result<()> {
        if let Some(rewind) = &mut self.pending_rewind {
            rewind.checkpoints.push(checkpoint);
            return Ok(());
        }
        match &mut self.storage {
            Storage::Memory(records) => records.push(Record::Checkpoint(checkpoint)),
            Storage::File(file, _) => file.write(&checkpoint.encode())?,
            Storage::Detached { .. } => {}
        }
        Ok(())
    }

    fn record(&mut self, record: Record, encode: impl FnOnce() -> Value) -> io::Result<()> {
        self.write_pending_permission()?;
        self.write_record(record, encode)
    }

    fn write_pending_permission(&mut self) -> io::Result<()> {
        match self.pending_permission.take() {
            Some(mode) => self.write_record(Record::PermissionSelection(mode.clone()), || {
                permission_record(&mode)
            }),
            None => Ok(()),
        }
    }

    fn write_record(&mut self, record: Record, encode: impl FnOnce() -> Value) -> io::Result<()> {
        match &mut self.storage {
            Storage::Memory(records) => records.push(record),
            Storage::File(file, _) => file.write(&encode())?,
            Storage::Detached { .. } => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
