use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::inbox::{expired, live, queued};
use super::{
    ATTACHED_INBOX, DeliveryPolicy, INBOX, INBOX_LOCK, Inbound, RECORD, Session, payload,
    unix_millis,
};
use crate::{managed_sessions, settings};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct WaitingMessage {
    pub(crate) sender: String,
    pub(crate) body: Arc<str>,
    stored_id: Option<String>,
}

impl Session {
    pub(crate) fn waiting_to_deliver(
        &self,
        previous: &[WaitingMessage],
    ) -> io::Result<Vec<WaitingMessage>> {
        let policy = self.current_policy();
        let deadline = self.review_duration(policy.inbound);
        waiting_messages(&self.path, policy, deadline, previous)
    }
}

pub(crate) fn waiting_in_background(
    input: &Path,
    previous: &[WaitingMessage],
) -> io::Result<Vec<WaitingMessage>> {
    let run = input.parent().expect("background run directory");
    let record = settings::read_object(&run.join(ATTACHED_INBOX), run)?;
    if record.is_empty() {
        return Ok(Vec::new());
    }
    let invalid = || io::Error::other("Invalid background peer inbox record");
    let registry = record
        .get("registry")
        .and_then(Value::as_str)
        .filter(|registry| {
            registry.strip_prefix("peers-").is_some_and(|hash| {
                hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        })
        .ok_or_else(invalid)?;
    let id = record
        .get("session_id")
        .and_then(Value::as_str)
        .and_then(|id| managed_sessions::parse_session_id(id).ok())
        .ok_or_else(invalid)?;
    let path = managed_sessions::state_directory()?
        .canonicalize()?
        .join(registry)
        .join(id);
    if settings::private_directory(&path)?.as_ref() != Some(&path) || !live(&path)? {
        return Ok(Vec::new());
    }
    let record = settings::read_object(&path.join(RECORD), &path)?;
    let policy = DeliveryPolicy::from_record(&record);
    match waiting_messages(&path, policy, None, previous) {
        Err(error) if error.kind() == io::ErrorKind::NotFound && !path.exists() => Ok(Vec::new()),
        result => result,
    }
}

fn waiting_messages(
    path: &Path,
    policy: DeliveryPolicy,
    deadline: Option<Duration>,
    previous: &[WaitingMessage],
) -> io::Result<Vec<WaitingMessage>> {
    let now = unix_millis();
    let _lock = settings::lock_personal_file(&path.join(INBOX_LOCK))?;
    let inbox = settings::read_object(&path.join(INBOX), path)?;
    let mut waiting = Vec::new();
    for item in queued(&inbox) {
        if policy.decision(item) != Inbound::Accept || expired(item, now, deadline) {
            continue;
        }
        let Some(sender) = item["sender"].as_str() else {
            continue;
        };
        let stored_id = payload::stored_id(item);
        if let Some(id) = stored_id
            && let Some(cached) = previous.iter().find(|message| {
                message.stored_id.as_deref() == Some(id) && message.sender == sender
            })
        {
            waiting.push(cached.clone());
        } else if let Some(text) = payload::text(path, item)? {
            waiting.push(WaitingMessage {
                sender: sender.to_owned(),
                body: Arc::from(text.as_ref()),
                stored_id: stored_id.map(str::to_owned),
            });
        }
    }
    Ok(waiting)
}
