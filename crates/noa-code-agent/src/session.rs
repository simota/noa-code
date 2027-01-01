use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read};
use std::path::Path;

use noa_code_core::file_lock::{FileLock, INHERITED_LOCK_GRACE, LockError};
use noa_code_core::{Block, Message, StopReason, TokenUsage};
use serde_json::Value;

use crate::RecordedUsage;

mod config;
mod context;
mod decode;
mod file;
mod goal;
mod journal;
mod message_log;
mod replay;
mod resume;
mod source;
mod tools;
mod usage;
mod wire;
pub use config::{ReviewBaseline, SessionAgent, SessionConfig, SessionWorktree, TaskInput};
use context::{PromptContext, rewind_prompt_index, validate_partial_compaction};
pub use context::{RecalledClipboard, RecalledPrompt, SessionContext};
use decode::{
    apply_directory_change, apply_instruction_refresh, decode_added_workspace,
    decode_context_usage, decode_request_metrics, decode_session_title, extension_name,
    legacy_turn_context, recorded_stop,
};
use file::{copy_prefix, new_session_file, private_file, read_header, session_header};
pub use goal::{GoalEvaluation, GoalVerdict};
pub use journal::{
    SessionJournal, SessionLogPosition, SessionTimeRecorder, SessionTimer, UsageRecorder,
    session_time_transcript,
};
use message_log::{
    color_record, completed_record, context_exceeded_record, git_branch_record, interrupted_record,
    message_record, model_selection_record, working_model_selection_record, write, write_record,
};
use replay::{Replay, replay};
pub use resume::SessionResume;
pub use source::SessionSource;
use tools::ToolBatch;
pub use usage::{PromptCacheHistory, PromptCacheReply, ReplyMetadata, ScheduledRun, SessionUsage};
use wire::{
    decode_invoked_skill, decode_parts, encode_invoked_skill, encode_parts, field, invalid,
    take_field,
};
pub use wire::{decode_message, decode_stop, encode_message, encode_stop};

#[derive(Clone)]
pub struct FileCheckpointRef {
    pub backup: String,
    pub message_uuid: Option<String>,
}

pub struct Session {
    journal: SessionJournal,
    pub config: SessionConfig,
    pub messages: Vec<Message>,
    pub stop: Option<StopReason>,
    pub completed_report: Option<String>,
    pub rejected_report: Option<String>,
}

impl Session {
    pub fn create(path: &Path, config: SessionConfig) -> io::Result<Self> {
        SessionResume::create(path, &config)?.activate()
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        SessionResume::open(path)?.activate()
    }

    pub fn read(path: &Path) -> io::Result<SavedSession> {
        let file = private_file(path, OpenOptions::new().read(true))?;
        let replayed = |file: &File, in_use| {
            let mut replay = replay(file, in_use)?;
            replay.load_session_time(path, file);
            Ok(replay.snapshot)
        };
        match FileLock::try_shared(file) {
            Ok(file) => replayed(&file, false),
            Err(LockError::Held(file)) => replayed(&file, true),
            Err(LockError::Failed(error)) => Err(error),
        }
    }

    pub fn held_elsewhere(path: &Path, wait_out_inherited: bool) -> io::Result<bool> {
        let file = private_file(path, OpenOptions::new().read(true))?;
        let lock = if wait_out_inherited {
            FileLock::shared_within(file, INHERITED_LOCK_GRACE)
        } else {
            FileLock::try_shared(file)
        };
        match lock {
            Ok(_) => Ok(false),
            Err(LockError::Held(_)) => Ok(true),
            Err(LockError::Failed(error)) => Err(error),
        }
    }

    pub fn into_journal(self) -> SessionJournal {
        self.journal
    }

    pub fn save(
        path: &Path,
        config: SessionConfig,
        messages: &[Message],
        stop: Option<&StopReason>,
    ) -> io::Result<Self> {
        if stop.is_some_and(crate::is_deferred) {
            return Err(invalid(
                "deferred calls must be saved with their tool batch journal",
            ));
        }
        let header = session_header(&config, false, false)?;
        let (file, last) = new_session_file(path, |file| {
            let mut out = BufWriter::new(file);
            write_record(&mut out, &header)?;
            let mut last = None;
            for (index, message) in messages.iter().enumerate() {
                let final_stop = (index + 1 == messages.len()).then_some(stop).flatten();
                last = recorded_stop(message, final_stop);
                write_record(&mut out, &message_record(message, last.as_ref(), None))?;
            }
            if stop == Some(&StopReason::Interrupted) && last != Some(StopReason::ToolUse) {
                write_record(&mut out, &interrupted_record())?;
                last = Some(StopReason::Interrupted);
            }
            if stop == Some(&StopReason::ContextExceeded)
                && last != Some(StopReason::ContextExceeded)
            {
                write_record(&mut out, &context_exceeded_record())?;
                last = Some(StopReason::ContextExceeded);
            }
            out.into_inner()
                .map_err(io::IntoInnerError::into_error)?
                .sync_data()?;
            Ok(last)
        })?;
        Ok(Self {
            journal: SessionJournal::from_file((file, path.to_owned()), None, None, messages),
            config,
            messages: messages.to_vec(),
            stop: last,
            completed_report: None,
            rejected_report: None,
        })
    }

    pub fn inspect(path: &Path) -> io::Result<SessionConfig> {
        Self::inspect_workspace(path, None).map(|(config, _)| config)
    }

    pub fn belongs_to_workspace(path: &Path, cwd: &Path) -> io::Result<bool> {
        let (config, added) = Self::inspect_workspace(path, Some(cwd))?;
        Ok(config.cwd == cwd || added)
    }

    fn inspect_workspace(
        path: &Path,
        candidate: Option<&Path>,
    ) -> io::Result<(SessionConfig, bool)> {
        let file = private_file(path, OpenOptions::new().read(true))?;
        let mut reader = BufReader::new(file);
        let (mut config, _, _, _) = read_header(&mut reader)?;
        let mut added = false;
        let mut line = Vec::new();
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 || line.last() != Some(&b'\n') {
                break;
            }
            if line
                .trim_ascii_start()
                .strip_prefix(b"{")
                .is_some_and(|fields| {
                    let fields = fields.trim_ascii_start();
                    fields.starts_with(b"\"working_directory\"")
                        || fields.starts_with(b"\"session_worktree\"")
                        || fields.starts_with(b"\"instruction_refresh\"")
                        || (candidate.is_some()
                            && fields.starts_with(b"\"added_working_directory\""))
                })
            {
                let record: Value = serde_json::from_slice(&line)?;
                if let Some(change) = record.get("working_directory") {
                    apply_directory_change(&mut config, change)?;
                }
                if let Some(refresh) = record.get("instruction_refresh") {
                    apply_instruction_refresh(&mut config, refresh)?;
                }
                if let Some(directory) = record.get("added_working_directory") {
                    added |= Some(decode_added_workspace(directory)?) == candidate;
                }
            }
        }
        Ok((config, added))
    }

    pub fn read_agent_name(path: &Path) -> io::Result<Option<String>> {
        let file = private_file(path, OpenOptions::new().read(true))?;
        let (config, _, _, _) = read_header(&mut BufReader::new(file))?;
        Ok(config.agent.map(|agent| agent.name))
    }

    pub fn read_initial_prompt(path: &Path) -> io::Result<Option<String>> {
        let file = private_file(path, OpenOptions::new().read(true))?;
        let mut reader = BufReader::new(file);
        read_header(&mut reader)?;
        let mut line = Vec::new();
        let mut stop = None;
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 || line.last() != Some(&b'\n') {
                return Ok(None);
            }
            let mut record: Value = serde_json::from_slice(&line)?;
            let Some(message) = record.get_mut("message").map(Value::take) else {
                continue;
            };
            let message = decode_message(message)?;
            if !message.has_user_input() {
                stop = decode_stop(&record["stop"])?;
                continue;
            }
            if let Some(input) = record.get_mut("task_input") {
                return Ok(Some(TaskInput::decode(input.take())?.text));
            }
            if record["turn_context"] == true
                || record["background_notification"] == true
                || legacy_turn_context(&message.blocks, stop.as_ref())
            {
                continue;
            }
            return Ok(message.blocks.into_iter().find_map(|block| match block {
                Block::Text(text) => Some(text),
                _ => None,
            }));
        }
    }

    pub fn read_name(path: &Path) -> io::Result<Option<String>> {
        Self::read_label(path, false)
    }

    pub fn read_name_or_title(path: &Path) -> io::Result<Option<String>> {
        Self::read_label(path, true)
    }

    fn read_label(path: &Path, include_title: bool) -> io::Result<Option<String>> {
        let file = private_file(path, OpenOptions::new().read(true))?;
        let length = file.metadata()?.len();
        let mut reader = BufReader::new(file.take(length));
        read_header(&mut reader)?;
        let mut name = None;
        let mut title = None;
        let mut line = Vec::new();
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 || line.last() != Some(&b'\n') {
                return Ok(name.or(title));
            }
            let fields = line
                .trim_ascii_start()
                .strip_prefix(b"{")
                .map(<[u8]>::trim_ascii_start);
            if fields.is_some_and(|fields| fields.starts_with(b"\"session_name\"")) {
                let record: Value = serde_json::from_slice(&line)?;
                name = Some(normalize_session_name(
                    record["session_name"]
                        .as_str()
                        .ok_or_else(|| invalid("invalid session name"))?,
                )?);
            } else if include_title
                && fields.is_some_and(|fields| fields.starts_with(b"\"session_title\""))
            {
                let record: Value = serde_json::from_slice(&line)?;
                title = Some(decode_session_title(&record)?);
            }
        }
    }

    pub fn read_usage(path: &Path) -> io::Result<Vec<RecordedUsage>> {
        Self::read_usage_records(path, false).map(|history| history.requests)
    }

    pub fn read_usage_with_runs(path: &Path) -> io::Result<SessionUsage> {
        Self::read_usage_records(path, true)
    }

    fn read_usage_records(path: &Path, include_runs: bool) -> io::Result<SessionUsage> {
        let file = private_file(path, OpenOptions::new().read(true))?;
        let length = file.metadata()?.len();
        let mut reader = BufReader::new(file.take(length));
        read_header(&mut reader)?;
        let mut usage = SessionUsage::default();
        let mut line = Vec::new();
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 || line.last() != Some(&b'\n') {
                break;
            }
            let has_key = |key: &[u8]| line.windows(key.len()).any(|bytes| bytes == key);
            if ![
                b"\"request_usage\"".as_slice(),
                b"\"model_usage\"".as_slice(),
            ]
            .iter()
            .any(|key| has_key(key))
                && !(include_runs && has_key(b"\"scheduled_run\""))
            {
                continue;
            }
            let record: Value = serde_json::from_slice(&line)?;
            if let Some(metrics) = record.get("request_usage") {
                usage.requests.push(decode_request_metrics(
                    Some(metrics),
                    decode_context_usage(&metrics["tokens"])?,
                )?);
            } else if let Some(value) = record.get("model_usage") {
                let tokens = if value.is_null() {
                    TokenUsage::default()
                } else {
                    decode_context_usage(value)?
                };
                let metrics = decode_request_metrics(record.get("request_metrics"), tokens)?;
                if metrics != RecordedUsage::default() {
                    usage.requests.push(metrics);
                }
            } else if include_runs
                && let Some(value) = record.get("scheduled_run").filter(|value| !value.is_null())
            {
                usage.scheduled_runs.push(ScheduledRun::decode(value)?);
            }
        }
        Ok(usage)
    }

    pub fn complete(&mut self, report: &str) -> io::Result<()> {
        self.journal.complete(report)
    }

    pub fn interrupt(&mut self) -> io::Result<()> {
        self.journal.interrupt()
    }

    pub fn context_exceeded(&mut self) -> io::Result<()> {
        self.journal.context_exceeded()
    }
}

pub struct SavedSession {
    pub config: SessionConfig,
    pub messages: Vec<Message>,
    pub stop: Option<StopReason>,
    pub sigterm_transcript_millis: Option<u64>,
    pub completed_report: Option<String>,
    pub rejected_report: Option<String>,
    pub in_use: bool,
    pub task_inputs: Vec<Option<TaskInput>>,
    pub name: Option<String>,
    pub context: SessionContext,
}

impl SavedSession {
    pub fn display_name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .or(self.context.generated_title.as_deref())
    }
}

pub fn normalize_session_name(name: &str) -> io::Result<String> {
    let name: String = name
        .chars()
        .map(|character| {
            if character.is_control()
                || matches!(
                    character,
                    '\u{00AD}' | '\u{061C}' | '\u{200B}'..='\u{200F}'
                        | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}'
                )
            {
                ' '
            } else {
                character
            }
        })
        .collect();
    let name: String = name.trim().chars().take(200).collect();
    let name = name.trim_end();
    if name.is_empty() {
        return Err(invalid("session name must contain visible characters"));
    }
    Ok(name.to_owned())
}

#[cfg(test)]
mod tests;
