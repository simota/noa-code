use std::collections::BTreeSet;
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use noa_code_core::ToolOutput;
use serde_json::{Value, json};

use super::team_storage::directory;
use crate::managed_sessions;
use crate::settings::{lock_personal_file, read_personal_file, replace_json_array};
use crate::tui::safe_text;

#[derive(Clone)]
pub(super) struct Inbox {
    team: PathBuf,
    recipient: String,
    file_stem: String,
    observation: Arc<Mutex<Observation>>,
}

#[derive(Default)]
struct Observation {
    seen: Option<FileStamp>,
    error: Option<String>,
}

#[derive(PartialEq, Eq)]
struct FileStamp {
    device: u64,
    inode: u64,
    changed_at: (i64, i64),
}

pub(super) struct ExternalMessage {
    pub(super) from: String,
    pub(super) text: String,
}

impl Inbox {
    pub(super) fn new(team: &Path, recipient: &str, agent_id: &str) -> Self {
        let file_stem = if recipient.len() <= 245
            && Path::new(recipient)
                .file_name()
                .and_then(|file| file.to_str())
                == Some(recipient)
        {
            recipient
        } else {
            agent_id
        };
        Self {
            team: team.to_owned(),
            recipient: recipient.to_owned(),
            file_stem: file_stem.to_owned(),
            observation: Arc::default(),
        }
    }

    fn paths(&self) -> io::Result<(PathBuf, PathBuf, PathBuf)> {
        if self.team.canonicalize()? != self.team {
            return Err(io::Error::other("team state directory changed"));
        }
        let dir = directory(&self.team.join("inboxes"))?;
        let file = dir.join(format!("{}.json", self.file_stem));
        let lock = dir.join(format!("{}.json.lock", self.file_stem));
        Ok((dir, file, lock))
    }

    fn edit(&self, update: impl FnOnce(&mut Vec<Value>) -> bool) -> io::Result<()> {
        let (dir, file, lock) = self.paths()?;
        let _lock = lock_personal_file(&lock)?;
        let mut messages: Vec<Value> = read_personal_file(&file, &dir)?
            .map(|bytes| serde_json::from_slice(&bytes))
            .transpose()?
            .unwrap_or_default();
        let before = messages.len();
        messages.retain(valid_message);
        let invalid = before - messages.len();
        if update(&mut messages) || invalid > 0 {
            match replace_json_array(&file, &messages) {
                Err(error) if error.kind() == ErrorKind::FileTooLarge => {
                    messages.retain(|entry| entry["read"] == false);
                    replace_json_array(&file, &messages)?;
                }
                result => result?,
            }
        }
        if invalid > 0 {
            eprintln!(
                "Discarded {invalid} invalid message(s) in {}'s inbox.",
                safe_text(&self.recipient)
            );
        }
        Ok(())
    }

    pub(super) fn append(&self, from: &str, text: &str) -> io::Result<String> {
        self.append_with_delivery(from, text, "in_process")
    }

    pub(super) fn append_external(&self, from: &str, text: &str) -> io::Result<String> {
        self.append_with_delivery(from, text, "external")
    }

    fn append_with_delivery(&self, from: &str, text: &str, delivery: &str) -> io::Result<String> {
        let id = managed_sessions::random_session_id()?;
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs();
        self.edit(|messages| {
            messages.push(json!({
                "id":id,
                "from":from,
                "text":text,
                "timestamp":timestamp,
                "read":false,
                "delivery":delivery,
            }));
            true
        })?;
        Ok(id)
    }

    pub(super) fn mark_read<'a>(&self, ids: impl Iterator<Item = &'a str>) {
        let ids: BTreeSet<_> = ids.collect();
        if ids.is_empty() {
            return;
        }
        let result = self.edit(|messages| {
            let mut changed = false;
            for entry in messages {
                if entry["id"].as_str().is_some_and(|id| ids.contains(id)) && entry["read"] == false
                {
                    entry["read"] = true.into();
                    changed = true;
                }
            }
            changed
        });
        if let Err(error) = result {
            eprintln!(
                "Cannot mark delivered messages read in {}'s inbox: {error}",
                safe_text(&self.recipient)
            );
        }
    }

    pub(super) fn take_external(&self) -> Vec<ExternalMessage> {
        let mut observation = self.observation.lock().expect("inbox observation");
        match self.read_external(&mut observation.seen) {
            Ok(messages) => {
                observation.error = None;
                messages
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => Vec::new(),
            Err(error) => {
                let error = error.to_string();
                if observation.error.as_ref() != Some(&error) {
                    eprintln!(
                        "Cannot receive messages from {}'s inbox: {error}",
                        safe_text(&self.recipient)
                    );
                    observation.error = Some(error);
                }
                Vec::new()
            }
        }
    }

    fn read_external(&self, seen: &mut Option<FileStamp>) -> io::Result<Vec<ExternalMessage>> {
        let file = self
            .team
            .join("inboxes")
            .join(format!("{}.json", self.file_stem));
        let metadata = match fs::symlink_metadata(file) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let stamp = FileStamp {
            device: metadata.dev(),
            inode: metadata.ino(),
            changed_at: (metadata.ctime(), metadata.ctime_nsec()),
        };
        if seen.as_ref() == Some(&stamp) {
            return Ok(Vec::new());
        }
        let mut received = Vec::new();
        self.edit(|entries| {
            let mut seen_ids: BTreeSet<_> = entries
                .iter()
                .filter(|entry| entry["read"] == true)
                .filter_map(|entry| entry["id"].as_str().map(str::to_owned))
                .collect();
            let mut changed = false;
            for entry in entries {
                if entry["read"] == false && entry["delivery"] != "in_process" {
                    if seen_ids.insert(entry["id"].as_str().expect("validated message ID").into()) {
                        received.push(ExternalMessage {
                            from: entry["from"].as_str().expect("validated sender").into(),
                            text: entry["text"].as_str().expect("validated text").into(),
                        });
                    }
                    entry["read"] = true.into();
                    changed = true;
                }
            }
            changed
        })?;
        *seen = Some(stamp);
        Ok(received)
    }
}

fn valid_message(message: &Value) -> bool {
    message["id"]
        .as_str()
        .is_some_and(|id| managed_sessions::parse_session_id(id).is_ok())
        && message["from"]
            .as_str()
            .is_some_and(|from| !from.is_empty())
        && message["text"].is_string()
        && message["timestamp"].is_u64()
        && message["read"].is_boolean()
}

pub(super) fn persist(
    inbox: Option<&Inbox>,
    from: &str,
    text: &str,
    message_type: Option<&str>,
) -> Result<Option<String>, ToolOutput> {
    inbox
        .map(|inbox| {
            inbox.append(from, text).map_err(|error| {
                let description =
                    message_type.map_or_else(|| "write".into(), |kind| format!("write the {kind}"));
                ToolOutput::error(format!(
                    "Failed to {description} to {}'s inbox — nothing was sent. {error}. Try again.",
                    safe_text(&inbox.recipient)
                ))
            })
        })
        .transpose()
}
