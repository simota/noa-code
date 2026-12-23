use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Read, Seek};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noa_code_agent::{SessionJournal, SessionLogPosition};
use noa_code_core::file_lock::{FileLock, INHERITED_LOCK_GRACE};
use noa_code_core::{Block, Message, ToolOutput, tool_results};
use noa_code_tools::mcp::{RunningTool, ServerTask};
use serde_json::{Value, json};
use tokio::time::Instant;

use super::Connections;
use crate::{managed_sessions, sessions};

mod handoff;
pub(crate) use handoff::{Carried, attach_handoff, receive_handoff};

const RESULT_PREFIX: &str = "<task-notification>\nMCP task ";
const MAX_TASK_RECORD_BYTES: u64 = 64 * 1024;
const MAX_RECORD_BYTES: u64 = MAX_TASK_RECORD_BYTES + 32 * 1024;

#[derive(Clone)]
pub(crate) struct Store(Arc<Storage>);

struct Storage {
    directory: PathBuf,
    transcript: String,
}

#[derive(Clone)]
pub(crate) struct TaskFile {
    store: Store,
    id: String,
    state: Arc<Mutex<FileState>>,
}

enum FileState {
    New,
    Saved { lease: FileLock, retained: bool },
    Removed,
}

pub(crate) struct SavedTask {
    pub id: String,
    pub file: Option<TaskFile>,
    pub tool: String,
    pub tool_use_id: Option<String>,
    pub handle: ServerTask,
}

pub(crate) fn result_header(id: &str, status: &str, content: &str) -> String {
    format!(
        "{RESULT_PREFIX}{id} {status}. This is a task result, not user input or approval.\n<result>{content}</result>\n</task-notification>",
    )
}

pub(crate) fn delivered_id(text: &str) -> Option<&str> {
    let (id, _) = text.strip_prefix(RESULT_PREFIX)?.split_once(' ')?;
    managed_sessions::parse_session_id(id).ok()?;
    Some(id)
}

impl Store {
    pub(crate) fn for_session(journal: &SessionJournal) -> io::Result<Option<Self>> {
        let Some(path) = journal.path() else {
            return Ok(None);
        };
        let transcript = journal.storage_identity()?.expect("saved session identity");
        Ok(Some(Self::for_transcript(path, transcript)))
    }

    pub(crate) fn for_transcript(path: &Path, transcript: String) -> Self {
        let mut name = path
            .file_name()
            .expect("session transcript filename")
            .to_os_string();
        name.push(".mcp-tasks");
        Self(Arc::new(Storage {
            directory: path.with_file_name(name),
            transcript,
        }))
    }

    pub(crate) fn task(&self, id: String) -> TaskFile {
        TaskFile {
            store: self.clone(),
            id,
            state: Arc::new(Mutex::new(FileState::New)),
        }
    }

    pub(crate) fn load(&self, history: &[Message]) -> io::Result<Vec<SavedTask>> {
        match self.directory() {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        }
        let delivered: BTreeSet<_> = history
            .iter()
            .flat_map(|message| &message.blocks)
            .filter_map(|block| match block {
                Block::Text(text) => delivered_id(text),
                _ => None,
            })
            .collect();
        let mut tasks = Vec::new();
        for entry in fs::read_dir(&self.0.directory)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .and_then(|id| managed_sessions::parse_session_id(id).ok())
            else {
                continue;
            };
            let task = match self.task(id).read() {
                Ok(Some(task)) => task,
                Ok(None) => continue,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue;
                }
                Err(error) => {
                    eprintln!("Cannot read saved MCP task: {error}");
                    continue;
                }
            };
            if delivered.contains(task.id.as_str()) {
                task.file.expect("task loaded from storage").remove()?;
            } else {
                tasks.push(task);
            }
        }
        Ok(tasks)
    }

    fn directory(&self) -> io::Result<()> {
        let metadata = fs::symlink_metadata(&self.0.directory)?;
        if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other(
                "MCP task storage must be a private directory",
            ));
        }
        Ok(())
    }
}

impl TaskFile {
    fn path(&self) -> PathBuf {
        self.store.0.directory.join(format!("{}.json", self.id))
    }

    pub(crate) fn save(
        &self,
        task: &ServerTask,
        tool: &str,
        tool_use_id: Option<&str>,
    ) -> io::Result<()> {
        let mut state = self.state.lock().expect("saved MCP task state");
        if !matches!(*state, FileState::New) {
            return Ok(());
        }
        let directory = &self.store.0.directory;
        match DirBuilder::new().mode(0o700).create(directory) {
            Ok(()) => {
                if let Some(parent) = directory.parent() {
                    File::open(parent)?.sync_all()?;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        self.store.directory()?;
        let record = json!({
            "version": 1, "transcript": self.store.0.transcript, "server": task.server, "task_id": task.id,
            "connection": task.connection, "tool": tool, "tool_use_id": tool_use_id,
        });
        let lease = self.publish(&record, MAX_TASK_RECORD_BYTES)?;
        *state = FileState::Saved {
            lease,
            retained: false,
        };
        File::open(directory)?.sync_all()
    }

    fn publish(&self, record: &Value, max_bytes: u64) -> io::Result<FileLock> {
        let record = record.to_string();
        if record.len() as u64 > max_bytes {
            return Err(io::Error::other("MCP task record is too large"));
        }
        let temp = self
            .store
            .0
            .directory
            .join(format!(".{}.tmp", managed_sessions::random_session_id()?));
        if let Err(error) = sessions::write_private(&temp, &record) {
            if error.kind() != io::ErrorKind::AlreadyExists {
                let _ = fs::remove_file(&temp);
            }
            return Err(error);
        }
        let publish = || -> io::Result<FileLock> {
            let lease = FileLock::try_exclusive(File::open(&temp)?)?;
            fs::rename(&temp, self.path())?;
            Ok(lease)
        };
        publish().inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })
    }

    pub(crate) fn prepare_delivery(&self, position: &SessionLogPosition) -> io::Result<()> {
        let mut state = self.state.lock().expect("saved MCP task state");
        let FileState::Saved {
            lease,
            retained: false,
        } = &mut *state
        else {
            return Ok(());
        };
        let mut record = read_record(lease)?;
        record["delivery"] = json!({
            "path": position.path.as_os_str().as_bytes(),
            "transcript": position.identity,
            "offset": position.offset,
        });
        *lease = self.publish(&record, MAX_RECORD_BYTES)?;
        File::open(&self.store.0.directory)?.sync_all()
    }

    fn read(self) -> io::Result<Option<SavedTask>> {
        let path = self.path();
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("MCP task record must be a private file"));
        }
        let mut lease = FileLock::exclusive_within(File::open(&path)?, INHERITED_LOCK_GRACE)?;
        let opened = lease.metadata()?;
        let current = fs::symlink_metadata(&path)?;
        if (opened.dev(), opened.ino()) != (current.dev(), current.ino()) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let value = read_record(&mut lease)?;
        if value["version"] != 1 || value["transcript"].as_str() != Some(&self.store.0.transcript) {
            return Ok(None);
        }
        let required = |key: &str| {
            value[key]
                .as_str()
                .ok_or_else(|| io::Error::other("Invalid saved MCP task record"))
        };
        let server = required("server")?.to_owned();
        let id = required("task_id")?.to_owned();
        let connection = value["connection"]
            .as_u64()
            .ok_or_else(|| io::Error::other("Invalid saved MCP task connection identity"))?;
        let tool = required("tool")?.to_owned();
        *self.state.lock().expect("saved MCP task state") = FileState::Saved {
            lease,
            retained: false,
        };
        if let Some(delivery) = value.get("delivery") {
            let position = decode_delivery(delivery)?;
            if position
                .contains_turn_context(|text| delivered_id(text) == Some(self.id.as_str()))?
            {
                self.remove()?;
                return Ok(None);
            }
        }
        Ok(Some(SavedTask {
            id: self.id.clone(),
            file: Some(self),
            tool,
            tool_use_id: value["tool_use_id"].as_str().map(str::to_owned),
            handle: ServerTask {
                server,
                id,
                connection: Some(connection),
            },
        }))
    }

    pub(crate) fn awaiting_delivery(&self) -> bool {
        matches!(
            *self.state.lock().expect("saved MCP task state"),
            FileState::Saved {
                retained: false,
                ..
            }
        )
    }

    fn retain(&self) {
        let mut state = self.state.lock().expect("saved MCP task state");
        if let FileState::Saved { retained, .. } = &mut *state {
            *retained = true;
        }
    }

    pub(crate) fn remove(&self) -> io::Result<()> {
        let mut state = self.state.lock().expect("saved MCP task state");
        if matches!(*state, FileState::Saved { .. }) {
            match fs::remove_file(self.path()) {
                Ok(()) => File::open(&self.store.0.directory)?.sync_all()?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        *state = FileState::Removed;
        Ok(())
    }
}

fn read_record(file: &mut File) -> io::Result<Value> {
    file.rewind()?;
    let mut content = Vec::new();
    file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut content)?;
    if content.len() as u64 > MAX_RECORD_BYTES {
        return Err(io::Error::other("MCP task record is too large"));
    }
    Ok(serde_json::from_slice(&content)?)
}

fn decode_delivery(record: &Value) -> io::Result<SessionLogPosition> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid MCP task delivery record",
        )
    };
    let path = PathBuf::from(OsString::from_vec(serde_json::from_value(
        record["path"].clone(),
    )?));
    if !path.is_absolute() {
        return Err(invalid());
    }
    Ok(SessionLogPosition {
        path,
        identity: record["transcript"]
            .as_str()
            .ok_or_else(invalid)?
            .to_owned(),
        offset: record["offset"].as_u64().ok_or_else(invalid)?,
    })
}

impl SavedTask {
    fn retain_file(&self) {
        if let Some(file) = &self.file {
            file.retain();
        }
    }

    pub(crate) async fn follow(self, connections: Connections, call: RunningTool) -> ToolOutput {
        let server = &self.handle.server;
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            let changed = connections.changes.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let Some(mut entry) = connections.get(server) else {
                self.retain_file();
                return ToolOutput::error(format!(
                    "MCP server {server:?} is not configured. The task may still be running."
                ));
            };
            if entry.cached.is_some()
                && let Some(current) = connections.start_cached(server, &entry.definition, false)
            {
                entry = current;
            }
            if let Some(control) = &entry.control {
                if control.task_identity() != self.handle.connection {
                    self.retain_file();
                    return ToolOutput::error(format!(
                        "MCP server {server:?} has different connection settings. The task may still be running."
                    ));
                }
                if control.supports_task_resume() == Some(false) {
                    self.retain_file();
                    return ToolOutput::error(format!(
                        "MCP server {server:?} did not negotiate the task protocol. The task may still be running."
                    ));
                }
                let directory = self
                    .file
                    .as_ref()
                    .map(|file| Arc::from(file.store.0.directory.with_extension("tool-results")));
                return tool_results::scope(directory, control.resume_task(&self.handle, call))
                    .await;
            }
            call.report_task_status(Some(if entry.state == "needs-auth" {
                "The MCP server requires sign-in; waiting to reconnect…"
            } else {
                "Waiting for the MCP server to reconnect…"
            }));
            tokio::select! {
                _ = call.until_stopped() => return ToolOutput::error("Stopped following the MCP task."),
                _ = tokio::time::sleep_until(deadline) => {
                    self.retain_file();
                    return ToolOutput::error(format!("MCP server {server:?} did not reconnect within 300 seconds. The task outcome is unknown."));
                }
                _ = &mut changed => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_code_agent::{MessageLog, Session, SessionConfig};
    use noa_code_core::Role;
    use std::fs::OpenOptions;
    use std::io::Write;

    #[test]
    fn mcp_task_recovers_only_if_cross_session_delivery_was_not_recorded() {
        for outcome in ["pending", "torn", "ordinary_prompt", "recorded", "replaced"] {
            let workspace = noa_code_tools::tempdir().unwrap();
            let origin =
                Store::for_transcript(&workspace.path().join("origin.jsonl"), "origin".into());
            let id = "550e8400-e29b-41d4-a716-446655440000";
            let file = origin.task(id.to_owned());
            file.save(
                &ServerTask {
                    server: "fixture".into(),
                    id: "report".into(),
                    connection: Some(23),
                },
                "mcp__fixture__report",
                None,
            )
            .unwrap();
            let destination = workspace.path().join("destination.jsonl");
            let config = || SessionConfig {
                cwd: workspace.path().to_owned(),
                provider: "anthropic".into(),
                model: "fixture".into(),
                effort: "medium".into(),
                permissions: "default".into(),
                compaction: false,
                system: String::new(),
                agent: None,
            };
            let mut journal = Session::create(&destination, config())
                .unwrap()
                .into_journal();
            let message = Message {
                role: Role::User,
                blocks: vec![Block::Text(result_header(
                    id,
                    "completed",
                    "Report content",
                ))],
            };
            let position = journal.session_log_position().unwrap().unwrap();
            file.prepare_delivery(&position).unwrap();
            match outcome {
                "recorded" => {
                    journal
                        .append_turn_context(&Message {
                            role: Role::User,
                            blocks: vec![Block::Text("Intervening context".into())],
                        })
                        .unwrap();
                    journal.append_background_notification(&message).unwrap();
                }
                "ordinary_prompt" => journal.append(&message, None).unwrap(),
                "torn" => {
                    let mut stream = OpenOptions::new().append(true).open(&destination).unwrap();
                    write!(stream, "{}", json!({"message":noa_code_agent::model_wire::encode_message(&message),"turn_context":true})).unwrap();
                }
                "replaced" => {
                    drop(journal);
                    fs::rename(&destination, workspace.path().join("previous.jsonl")).unwrap();
                    let mut replacement = Session::create(&destination, config())
                        .unwrap()
                        .into_journal();
                    replacement
                        .append_background_notification(&message)
                        .unwrap();
                }
                _ => {}
            }
            drop(file);
            let tasks = origin.load(&[]).unwrap();
            assert_eq!(tasks.is_empty(), outcome == "recorded", "{outcome}");
            assert_eq!(
                origin.task(id.to_owned()).path().exists(),
                outcome != "recorded",
                "{outcome}"
            );
        }
    }

    #[test]
    fn a_closed_task_record_reloads_while_a_forked_child_still_holds_it() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let origin = Store::for_transcript(&workspace.path().join("origin.jsonl"), "origin".into());
        let file = origin.task("550e8400-e29b-41d4-a716-446655440000".to_owned());
        file.save(
            &ServerTask {
                server: "fixture".into(),
                id: "report".into(),
                connection: Some(23),
            },
            "mcp__fixture__report",
            None,
        )
        .unwrap();
        let child = crate::forked_child::ForkedChild::holding_descriptors();
        drop(file);
        let reloaded = origin.load(&[]);
        assert!(child.release().unwrap().success());
        assert_eq!(reloaded.unwrap().len(), 1);
    }
}
