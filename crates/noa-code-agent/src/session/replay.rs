use crate::SessionConfig;
use noa_code_core::file_lock::FileLock;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use noa_code_core::{Message, StopReason};
use serde_json::Value;

use super::{
    PromptContext, ReviewBaseline, SavedSession, Session, SessionContext, SessionJournal,
    TaskInput, ToolBatch, invalid, journal, read_header, rewind_prompt_index,
};

mod compaction;
mod settings;
mod tool_batch;
mod turn;

pub(super) struct Replay {
    pub(super) snapshot: SavedSession,
    pub(super) review_baseline: Option<ReviewBaseline>,
    pub(super) pending_tools: Option<ToolBatch>,
    prompt_contexts: Vec<PromptContext>,
    pub(super) complete_bytes: u64,
    pub(super) torn: bool,
}

impl Replay {
    pub(super) fn into_session(self, file: Option<(FileLock, PathBuf)>) -> Session {
        Session {
            journal: SessionJournal::from_replay(
                file,
                self.review_baseline,
                self.pending_tools,
                self.snapshot.task_inputs,
                self.snapshot.name,
                self.snapshot.context,
                self.prompt_contexts,
            ),
            config: self.snapshot.config,
            messages: self.snapshot.messages,
            stop: self.snapshot.stop,
            completed_report: self.snapshot.completed_report,
            rejected_report: self.snapshot.rejected_report,
        }
    }
}

impl Replay {
    pub(super) fn load_session_time(&mut self, path: &Path, transcript: &File) {
        match journal::read_session_time(path, transcript) {
            Ok(elapsed_ms) => {
                let context = &mut self.snapshot.context;
                context.session_duration_ms = context.session_duration_ms.max(elapsed_ms);
            }
            Err(error) => eprintln!("Cannot read stored session duration: {error}"),
        }
    }
}

pub(super) fn replay(file: impl Read, in_use: bool) -> io::Result<Replay> {
    let mut reader = BufReader::new(file);
    let (config, complete_bytes, system_prompt_unrecorded, code_mode) = read_header(&mut reader)?;
    let mut line = Vec::new();
    let mut torn = false;
    let mut state = ReplayState {
        config,
        complete_bytes,
        messages: Vec::new(),
        stop: None,
        sigterm_transcript_millis: None,
        review_baseline: None,
        completed_report: None,
        rejected_report: None,
        pending_tools: None,
        task_inputs: Vec::new(),
        prompt_contexts: Vec::new(),
        name: None,
        context: SessionContext {
            system_prompt_unrecorded,
            code_mode,
            ..SessionContext::default()
        },
    };
    let mut continuation = Vec::<Value>::new().into_iter();
    loop {
        let (mut record, bytes) = match continuation.next() {
            Some(record) => (record, 0),
            None => {
                line.clear();
                let bytes = reader.read_until(b'\n', &mut line)?;
                if bytes == 0 {
                    break;
                }
                if line.last() != Some(&b'\n') {
                    torn = true;
                    break;
                }
                (serde_json::from_slice(&line)?, bytes)
            }
        };
        if state.apply_setting(&mut record)? {
            state.complete_bytes += bytes as u64;
            continue;
        }
        let completed_turn = state.completed_report.is_some();
        state.completed_report = None;
        state.rejected_report = None;
        state.sigterm_transcript_millis = None;
        state.context.remaining_model_requests = None;
        state.context.paused_after_tools = false;
        if let Some(before) = record.get_mut("conversation_rewind").map(Value::take) {
            if let Some(records) = rewind_continuation(&mut record)? {
                continuation = records.into_iter();
            }
            state.rewind(&record, before)?;
        } else if state.pending_tools.is_some() {
            state.tool_progress(&mut record)?;
        } else if record.get("context_compaction").is_some() {
            state.compact(&mut record)?;
        } else if !state.turn_state(&mut record)? {
            state.message(&mut record, bytes, completed_turn)?;
        }
        state.complete_bytes += bytes as u64;
    }
    Ok(state.finish(in_use, torn))
}

struct ReplayState {
    config: SessionConfig,
    complete_bytes: u64,
    messages: Vec<Message>,
    stop: Option<StopReason>,
    sigterm_transcript_millis: Option<u64>,
    review_baseline: Option<ReviewBaseline>,
    completed_report: Option<String>,
    rejected_report: Option<String>,
    pending_tools: Option<ToolBatch>,
    task_inputs: Vec<Option<TaskInput>>,
    prompt_contexts: Vec<PromptContext>,
    name: Option<String>,
    context: SessionContext,
}

impl ReplayState {
    fn finish(self, in_use: bool, torn: bool) -> Replay {
        Replay {
            review_baseline: self.review_baseline,
            pending_tools: self.pending_tools,
            prompt_contexts: self.prompt_contexts,
            snapshot: SavedSession {
                config: self.config,
                messages: self.messages,
                stop: self.stop,
                sigterm_transcript_millis: self.sigterm_transcript_millis,
                completed_report: self.completed_report,
                rejected_report: self.rejected_report,
                in_use,
                task_inputs: self.task_inputs,
                name: self.name,
                context: self.context,
            },
            complete_bytes: self.complete_bytes,
            torn,
        }
    }

    fn rewind(&mut self, record: &Value, before: Value) -> io::Result<()> {
        if record.as_object().is_none_or(|fields| fields.len() != 1) || self.pending_tools.is_some()
        {
            return Err(invalid("invalid conversation rewind record"));
        }
        let before = before
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| invalid("invalid conversation rewind boundary"))?;
        let prompt = rewind_prompt_index(&self.messages, before)?;
        self.prompt_contexts[prompt].restore(&mut self.context);
        self.prompt_contexts.truncate(prompt);
        self.messages.truncate(before);
        self.context.truncate_message_metadata(&self.messages);
        self.task_inputs.truncate(prompt);
        self.context.turn_effort = None;
        self.context.turn_model = None;
        self.stop = (before > 0).then_some(StopReason::EndTurn);
        self.review_baseline = None;
        Ok(())
    }
}

fn rewind_continuation(record: &mut Value) -> io::Result<Option<Vec<Value>>> {
    if let Some(records) = record
        .as_object_mut()
        .expect("conversation rewind record is an object")
        .remove("continuation")
    {
        let Value::Array(records) = records else {
            return Err(invalid("invalid conversation rewind continuation"));
        };
        let Some((prompt, checkpoints)) = records.split_last() else {
            return Err(invalid("missing prompt after conversation rewind"));
        };
        if !prompt.as_object().is_some_and(|fields| {
            fields.contains_key("message")
                && fields.keys().all(|key| {
                    matches!(
                        key.as_str(),
                        "message"
                            | "stop"
                            | "review_baseline"
                            | "task_input"
                            | "turn_model"
                            | "background_notification"
                            | "turn_context"
                            | "start_hook_outputs"
                    )
                })
        }) || !checkpoints.iter().all(|checkpoint| {
            checkpoint.get("context_compaction").is_some()
                || checkpoint.get("context_usage").is_some()
                || checkpoint.get("file_reads").is_some()
                || checkpoint.get("mcp_skill_manifests").is_some()
                || checkpoint.get("peer_idle_notice").is_some()
                || checkpoint["turn_selection_reset"] == true
        }) {
            return Err(invalid("invalid conversation rewind continuation"));
        }
        return Ok(Some(records));
    }
    Ok(None)
}
