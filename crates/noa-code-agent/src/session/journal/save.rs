use std::collections::BTreeSet;
use std::io::{self, BufWriter};
use std::path::Path;
use std::sync::Arc;

use noa_code_core::file_lock::FileLock;
use noa_code_core::{Block, Message};

use super::{
    JournalFile, PromptHistory, Record, Rewind, SessionTiming, Storage, added_workspace_record,
    advisor_pairing_record, conversation_ended_record, directory_record, input_record,
    instruction_refresh_record, model_reply_record, name_record, permission_record,
    plan_approval_record, recalled_prompts_record, request_usage_record, session_time_record,
    title_record, tool_batch_record, with_line_changes, worktree_record,
};
use crate::{
    RecordedUsage, SessionJournal,
    session::tools::{dispatch_record, result_record, results_complete_record},
    session::{
        SessionConfig, TaskInput, invalid, new_session_file, normalize_session_name,
        session_header, working_model_selection_record, write_record,
    },
};

fn save_records(
    path: &Path,
    (config, system_prompt_unrecorded, code_mode, elapsed_ms): (&SessionConfig, bool, bool, u64),
    records: &[Record],
    messages: &[Message],
    task_inputs: &[Option<TaskInput>],
    pending_rewind: Option<&Rewind>,
    (concurrent_usage, prompt_history, added_workspaces): (
        &[RecordedUsage],
        &PromptHistory,
        &BTreeSet<String>,
    ),
) -> io::Result<FileLock> {
    let header = session_header(config, system_prompt_unrecorded, code_mode)?;
    let history = JournalHistory::chronological(records, messages, task_inputs, pending_rewind)?;
    let (file, ()) = new_session_file(path, |file| {
        let mut out = BufWriter::new(file);
        write_record(&mut out, &header)?;
        let mut messages = history.messages.into_iter().peekable();
        let mut task_inputs = history.inputs.into_iter();
        let mut rewind: Option<&Rewind> = None;
        for record in records {
            let value = match record {
                Record::Message {
                    stop,
                    baseline,
                    turn_model,
                    turn_context,
                    start_hook_outputs,
                } => {
                    let message = messages
                        .next()
                        .ok_or_else(|| invalid("missing message in conversation history"))?;
                    let task = if message.has_user_input() {
                        task_inputs.next().and_then(Option::as_ref)
                    } else {
                        None
                    };
                    let input = input_record(
                        message,
                        stop.as_ref(),
                        baseline.as_ref(),
                        task,
                        turn_model.as_deref(),
                        *turn_context,
                        start_hook_outputs.as_deref(),
                    );
                    match rewind.take() {
                        Some(rewind) => rewind.continue_with(input),
                        None => input,
                    }
                }
                Record::Checkpoint(checkpoint) => checkpoint.encode(),
                Record::ModelReply(stop, usage, boundary) => model_reply_record(
                    messages
                        .next()
                        .ok_or_else(|| invalid("missing model reply"))?,
                    stop,
                    usage,
                    *boundary,
                ),
                Record::Rename(name) => name_record(name),
                Record::Title(title) => title_record(title),
                Record::RequestUsage(usage) => request_usage_record(usage),
                Record::AdvisorPairingRejected => advisor_pairing_record(true),
                Record::Color(color) => crate::session::color_record(color.as_deref()),
                Record::GitBranch(branch) => crate::session::git_branch_record(branch.as_deref()),
                Record::Goal(condition) => serde_json::json!({"session_goal":condition}),
                Record::GoalEvaluation(evaluation) => evaluation.encode(),
                Record::TaskListExpanded(expanded) => {
                    serde_json::json!({"task_list_expanded":expanded})
                }
                Record::DirectoryChanged(cwd, system) => directory_record(cwd, system),
                Record::InstructionRefresh(system, range) => {
                    instruction_refresh_record(system, range)
                }
                Record::Worktree(worktree, directory) => worktree_record(
                    worktree.as_ref(),
                    directory
                        .as_ref()
                        .map(|(cwd, system)| (cwd.as_path(), system.as_str())),
                ),
                Record::PermissionSelection(mode) => permission_record(mode),
                Record::Rewound(pending) => {
                    rewind = Some(pending);
                    continue;
                }
                Record::ToolBatch => tool_batch_record(
                    messages
                        .next()
                        .ok_or_else(|| invalid("missing tool batch"))?,
                ),
                Record::ToolDispatch(indices) => dispatch_record(indices),
                Record::ToolDeferred => serde_json::json!({"tool_deferred":true}),
                Record::ToolResult(index, update, context, line_changes) => {
                    let Some(Block::ToolResult {
                        content,
                        parts,
                        is_error,
                        ..
                    }) = messages
                        .peek()
                        .and_then(|message| message.blocks.get(*index))
                    else {
                        return Err(invalid("missing tool result in conversation history"));
                    };
                    with_line_changes(
                        result_record(
                            *index,
                            content,
                            *is_error,
                            update.as_ref(),
                            parts,
                            context.as_deref(),
                        ),
                        *line_changes,
                    )
                }
                Record::ToolResultsComplete
                | Record::ConversationEnded
                | Record::PlanApproved(_, _) => {
                    messages
                        .next()
                        .ok_or_else(|| invalid("missing tool results"))?;
                    match record {
                        Record::PlanApproved(context, mode) => plan_approval_record(context, mode),
                        Record::ConversationEnded => conversation_ended_record(),
                        _ => results_complete_record(),
                    }
                }
            };
            write_record(&mut out, &value)?;
        }
        if messages.next().is_some() {
            return Err(invalid("missing record in conversation journal"));
        }
        for usage in concurrent_usage {
            write_record(&mut out, &request_usage_record(usage))?;
        }
        if elapsed_ms != 0 {
            write_record(&mut out, &session_time_record(elapsed_ms))?;
        }
        for (after, entries) in &prompt_history.recalled {
            write_record(&mut out, &recalled_prompts_record(*after, entries))?;
        }
        for directory in added_workspaces {
            write_record(&mut out, &added_workspace_record(directory))?;
        }
        if let Some(effort) = &prompt_history.turn_effort_update {
            write_record(
                &mut out,
                &working_model_selection_record(&config.model, &config.effort, effort.as_deref()),
            )?;
        }
        out.into_inner()
            .map_err(io::IntoInnerError::into_error)?
            .sync_data()
    })?;
    Ok(file)
}

struct JournalHistory<'a> {
    messages: Vec<&'a Message>,
    inputs: Vec<&'a Option<TaskInput>>,
}

impl<'a> JournalHistory<'a> {
    fn chronological(
        records: &'a [Record],
        messages: &'a [Message],
        inputs: &'a [Option<TaskInput>],
        pending_rewind: Option<&'a Rewind>,
    ) -> io::Result<Self> {
        let mut active: Vec<_> = messages.iter().collect();
        let mut active_inputs: Vec<_> = inputs.iter().collect();
        if let Some(rewind) = pending_rewind {
            active.extend(&rewind.messages);
            active_inputs.extend(&rewind.inputs);
        }
        let mut history = Self {
            messages: Vec::new(),
            inputs: Vec::new(),
        };
        for record in records.iter().rev() {
            match record {
                Record::Message { .. }
                | Record::ModelReply(..)
                | Record::ToolBatch
                | Record::ToolResultsComplete
                | Record::ConversationEnded
                | Record::PlanApproved(..) => {
                    let message = active
                        .pop()
                        .ok_or_else(|| invalid("missing message in conversation history"))?;
                    if message.has_user_input() {
                        history.inputs.push(active_inputs.pop().ok_or_else(|| {
                            invalid("missing user prompt in conversation history")
                        })?);
                    }
                    history.messages.push(message);
                }
                Record::Rewound(rewind) => {
                    active.extend(&rewind.messages);
                    active_inputs.extend(&rewind.inputs);
                }
                _ => {}
            }
        }
        if !active.is_empty() || !active_inputs.is_empty() {
            return Err(invalid("missing record in conversation journal"));
        }
        history.messages.reverse();
        history.inputs.reverse();
        Ok(history)
    }
}

impl SessionJournal {
    pub fn save(
        &mut self,
        path: &Path,
        config: &SessionConfig,
        messages: &[Message],
    ) -> io::Result<()> {
        let records = match &self.storage {
            Storage::File(..) => return self.copy_saved(path, None),
            Storage::Detached { .. } => {
                return Err(io::Error::other("session persistence is disabled"));
            }
            Storage::Memory(records) => records,
        };
        let timing = self
            .timing
            .as_ref()
            .map(SessionTiming::lock_and_record)
            .transpose()?;
        let elapsed_ms = timing
            .as_ref()
            .map_or(self.context.session_duration_ms, |(_, elapsed)| *elapsed);
        let mut concurrent = self.usage.state.lock().expect("concurrent session usage");
        let mut prompt_history = self.prompt_history.lock().expect("prompt history");
        let mut workspace_history = self.workspace_history.lock().expect("workspace history");
        let file = save_records(
            path,
            (
                config,
                self.context.system_prompt_unrecorded,
                self.context.code_mode,
                elapsed_ms,
            ),
            records,
            messages,
            &self.task_inputs,
            self.pending_rewind.as_ref(),
            (
                &concurrent.records,
                &prompt_history,
                &workspace_history.added,
            ),
        )?;
        let file = JournalFile::new(file, self.name.take());
        concurrent.file = Some(file.clone());
        prompt_history.file = Some(Arc::downgrade(&file.0));
        workspace_history.file = Some(Arc::downgrade(&file.0));
        if let Some((mut checkpoint, elapsed_ms)) = timing {
            checkpoint.file = Some((file.clone(), path.to_owned()));
            checkpoint.persisted_ms = elapsed_ms;
        }
        self.storage = Storage::File(file, path.to_owned());
        if let Some(rewind) = &mut self.pending_rewind {
            rewind.messages = Vec::new();
            rewind.inputs = Vec::new();
        }
        Ok(())
    }

    pub fn branch(&mut self, path: &Path, name: &str) -> io::Result<()> {
        self.copy_saved(path, Some(normalize_session_name(name)?))
    }

    fn copy_saved(&mut self, path: &Path, branch: Option<String>) -> io::Result<()> {
        let Storage::File(file, current_path) = &mut self.storage else {
            return Err(io::Error::other(
                "save the current session before branching",
            ));
        };
        let timing = self
            .timing
            .as_ref()
            .map(SessionTiming::lock_and_record)
            .transpose()?;
        let elapsed_ms = timing
            .as_ref()
            .map_or(self.context.session_duration_ms, |(_, elapsed)| *elapsed);
        let mut concurrent = self.usage.state.lock().expect("concurrent session usage");
        let mut records = Vec::new();
        if let Some(name) = &branch {
            records.push(name_record(name));
        }
        if elapsed_ms != 0 {
            records.push(session_time_record(elapsed_ms));
        }
        if branch.is_some() && self.context.advisor_pairing_rejected {
            records.push(advisor_pairing_record(false));
        }
        file.copy_to(path, &records, branch.as_deref())?;
        *current_path = path.to_owned();
        if branch.is_some() {
            self.context.recorded_usage.append(&mut concurrent.records);
            self.context.advisor_pairing_rejected = false;
        }
        if let Some((mut checkpoint, _)) = timing {
            checkpoint.file = Some((file.clone(), path.to_owned()));
        }
        Ok(())
    }
}
