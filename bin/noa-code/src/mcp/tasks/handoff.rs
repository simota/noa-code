use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use noa_code_tools::mcp::ServerTask;
use serde_json::{Value, json};

use super::{SavedTask, Storage, Store, TaskFile, delivered_id};
use crate::managed_sessions::parse_session_id;

const MAX_BYTES: u64 = 4 * 1024 * 1024;
const F_SETFD: i32 = 2;
const FD_CLOEXEC: i32 = 1;

unsafe extern "C" {
    fn fcntl(fd: i32, command: i32, ...) -> i32;
    fn geteuid() -> u32;
}

pub(crate) enum Carried {
    Follow(SavedTask),
    Complete {
        id: String,
        text: String,
        file: Option<TaskFile>,
    },
}

impl TaskFile {
    pub(crate) fn handoff_origin(&self) -> io::Result<Value> {
        let directory = std::path::absolute(&self.store.0.directory)?;
        Ok(json!({
            "directory": directory.as_os_str().as_bytes(),
            "transcript": self.store.0.transcript,
        }))
    }
}

impl Carried {
    fn decode(record: Value) -> io::Result<Option<Self>> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid MCP task handoff");
        let required = |key: &str| record[key].as_str().ok_or_else(invalid);
        let id = parse_session_id(required("id")?).map_err(|_| invalid())?;
        let saved = if let Some(origin) = record.get("origin").filter(|value| !value.is_null()) {
            let directory = PathBuf::from(OsString::from_vec(serde_json::from_value(
                origin["directory"].clone(),
            )?));
            let transcript = origin["transcript"].as_str().ok_or_else(invalid)?;
            if !directory.is_absolute()
                || directory.extension().is_none_or(|ext| ext != "mcp-tasks")
            {
                return Err(invalid());
            }
            let store = Store(Arc::new(Storage {
                directory,
                transcript: transcript.into(),
            }));
            match store
                .directory()
                .and_then(|()| store.task(id.clone()).read())
            {
                Ok(Some(saved)) => Some(saved),
                Ok(None) => return Ok(None),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        if let Some(text) = record["result"].as_str() {
            if delivered_id(text) != Some(&id) {
                return Err(invalid());
            }
            return Ok(Some(Self::Complete {
                id,
                text: text.to_owned(),
                file: saved.and_then(|saved| saved.file),
            }));
        }
        let task = match saved {
            Some(saved) => saved,
            None => SavedTask {
                id,
                file: None,
                tool: required("tool")?.into(),
                tool_use_id: record["tool_use_id"].as_str().map(str::to_owned),
                handle: ServerTask {
                    server: required("server")?.into(),
                    id: required("task_id")?.into(),
                    connection: Some(record["connection"].as_u64().ok_or_else(invalid)?),
                },
            },
        };
        Ok(Some(Self::Follow(task)))
    }
}

pub(crate) fn attach_handoff(command: &mut Command, records: &[Value]) -> io::Result<()> {
    if records.is_empty() {
        return Ok(());
    }
    let encoded = serde_json::to_vec(records)?;
    if encoded.len() as u64 > MAX_BYTES {
        return Err(io::Error::other("MCP task handoff is too large"));
    }
    let temp = noa_code_tools::tempdir()?;
    let path = temp.path().join("mcp-task-handoff");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    fs::remove_file(path)?;
    file.write_all(&encoded)?;
    file.seek(SeekFrom::Start(0))?;
    command.arg(format!("--mcp-task-handoff={}", file.as_raw_fd()));
    unsafe {
        command.pre_exec(move || descriptor_flags(file.as_raw_fd(), 0));
    }
    Ok(())
}

pub(crate) fn receive_handoff(fd: i32) -> io::Result<Vec<Carried>> {
    if fd < 3 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid MCP task descriptor",
        ));
    }
    descriptor_flags(fd, FD_CLOEXEC)?;
    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.nlink() != 0
        || metadata.uid() != unsafe { geteuid() }
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.len() > MAX_BYTES
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid MCP task handoff file",
        ));
    }
    let mut encoded = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut encoded)?;
    if encoded.len() as u64 > MAX_BYTES {
        return Err(io::Error::other("MCP task handoff is too large"));
    }
    let records: Vec<Value> = serde_json::from_slice(&encoded)?;
    let mut carried = Vec::new();
    for record in records {
        match Carried::decode(record) {
            Ok(Some(task)) => carried.push(task),
            Ok(None) => {}
            Err(error) => eprintln!("Cannot restore carried MCP task: {error}"),
        }
    }
    Ok(carried)
}

fn descriptor_flags(fd: i32, flags: i32) -> io::Result<()> {
    if unsafe { fcntl(fd, F_SETFD, flags) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_task_handoff_uses_the_original_file_for_completion() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let id = "550e8400-e29b-41d4-a716-446655440000";
        let origin_path = if cfg!(target_os = "macos") {
            workspace.path().join("origin-引継ぎ.jsonl")
        } else {
            workspace
                .path()
                .join(OsString::from_vec(b"origin-\xff.jsonl".to_vec()))
        };
        let store = Store::for_transcript(&origin_path, "origin".into());
        let file = store.task(id.into());
        let handle = ServerTask {
            server: "fixture".into(),
            id: "report".into(),
            connection: Some(23),
        };
        file.save(&handle, "mcp__fixture__report", Some("tool-use"))
            .unwrap();
        let origin = file.handoff_origin().unwrap();
        assert!(store.load(&[]).unwrap().is_empty());
        drop(file);
        let Some(Carried::Follow(saved)) =
            Carried::decode(json!({"id":id,"origin":origin})).unwrap()
        else {
            panic!("saved MCP task was not followed");
        };
        assert_eq!(saved.handle.connection, Some(23));
        assert_eq!(saved.tool_use_id.as_deref(), Some("tool-use"));
        drop(saved);
        let result = super::super::result_header(id, "completed", "Report content");
        let record = json!({"id":id,"origin":origin,"result":result});
        let Some(Carried::Complete {
            file: Some(delivery),
            text,
            ..
        }) = Carried::decode(record.clone()).unwrap()
        else {
            panic!("completed MCP task was not carried");
        };
        assert_eq!(text, result);
        delivery.remove().unwrap();
        assert!(Carried::decode(record).unwrap().is_none());
    }

    #[test]
    fn mcp_task_handoff_can_follow_tasks_without_a_transcript() {
        let id = "550e8400-e29b-41d4-a716-446655440000";
        let Some(Carried::Follow(saved)) =
            Carried::decode(json!({"id":id,"tool":"mcp__fixture__report",
            "server":"fixture","task_id":"report","connection":23}))
            .unwrap()
        else {
            panic!("transient MCP task was not followed");
        };
        assert_eq!(saved.id, id);
        assert_eq!(saved.handle.id, "report");
        assert!(saved.file.is_none());
    }
}
