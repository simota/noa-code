use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use noa_code_core::read_path::open_canonical_regular_file;
use serde_json::{Map, Value, json};

use super::{INBOX, MAX_MESSAGE_CHARS, peer_preview, queued};
use crate::{managed_sessions, settings};

const MAX_INLINE_BYTES: usize = 1024;
const MAX_PAYLOAD_BYTES: usize = MAX_MESSAGE_CHARS * 3;
const PREFIX: &str = "payload-";
const SUFFIX: &str = ".txt";

pub(super) fn stored_id(item: &Value) -> Option<&str> {
    item["id"].as_str().filter(|_| item["stored"] == true)
}

fn path_for(inbox: &Path, id: &str) -> io::Result<PathBuf> {
    let id = managed_sessions::parse_session_id(id).map_err(io::Error::other)?;
    Ok(inbox.join(format!("{PREFIX}{id}{SUFFIX}")))
}

pub(super) fn text<'a>(inbox: &Path, item: &'a Value) -> io::Result<Option<Cow<'a, str>>> {
    if item["stored"] != true {
        return Ok(item["text"].as_str().map(Cow::Borrowed));
    }
    let id = stored_id(item).ok_or_else(|| io::Error::other("Missing peer payload ID"))?;
    let file = open_canonical_regular_file(&path_for(inbox, id)?)?;
    let metadata = file.metadata()?;
    if metadata.uid() != noa_code_core::effective_uid()
        || metadata.mode() & 0o077 != 0
        || metadata.len() > MAX_PAYLOAD_BYTES as u64
    {
        return Err(io::Error::other(
            "Expected a private, bounded peer payload file",
        ));
    }
    let mut text = String::new();
    file.take(MAX_PAYLOAD_BYTES as u64 + 1)
        .read_to_string(&mut text)?;
    if text.len() > MAX_PAYLOAD_BYTES {
        return Err(io::Error::other("Peer payload exceeds its storage limit"));
    }
    Ok(Some(Cow::Owned(text)))
}

#[derive(Default)]
struct Uncommitted(Vec<PathBuf>);

impl Uncommitted {
    fn write(&mut self, path: PathBuf, text: &str) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        self.0.push(path);
        file.write_all(text.as_bytes())?;
        file.sync_data()
    }
}

impl Drop for Uncommitted {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

pub(super) fn commit(directory: &Path, inbox: &mut Map<String, Value>) -> io::Result<()> {
    let mut payloads = Uncommitted::default();
    if let Some(Value::Array(messages)) = inbox.get_mut("messages") {
        for item in messages {
            let Some(body) = item["text"]
                .as_str()
                .filter(|text| text.len() > MAX_INLINE_BYTES)
            else {
                continue;
            };
            let id = match item["id"].as_str() {
                Some(id) => managed_sessions::parse_session_id(id).map_err(io::Error::other)?,
                None => managed_sessions::random_session_id()?,
            };
            payloads.write(path_for(directory, &id)?, body)?;
            let preview = peer_preview(body);
            let message = item.as_object_mut().expect("peer message object");
            message.remove("text");
            message.insert("id".into(), json!(id));
            message.insert("preview".into(), json!(preview));
            message.insert("stored".into(), Value::Bool(true));
        }
    }
    settings::replace_object(&directory.join(INBOX), inbox)?;
    payloads.0.clear();
    remove_unreferenced(directory, inbox);
    Ok(())
}

fn remove_unreferenced(directory: &Path, inbox: &Map<String, Value>) {
    let retained: BTreeSet<_> = queued(inbox).iter().filter_map(stored_id).collect();
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if let Some(id) = name
            .to_str()
            .and_then(|name| name.strip_prefix(PREFIX))
            .and_then(|name| name.strip_suffix(SUFFIX))
            && !retained.contains(id)
            && managed_sessions::parse_session_id(id).is_ok()
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_index_commit_leaves_published_payloads_and_removes_new_ones() {
        let directory = noa_code_tools::tempdir().unwrap();
        let old_id = managed_sessions::random_session_id().unwrap();
        let old_path = path_for(directory.path(), &old_id).unwrap();
        fs::write(&old_path, "previously committed").unwrap();
        fs::create_dir(directory.path().join(INBOX)).unwrap();
        let new_id = managed_sessions::random_session_id().unwrap();
        let new_path = path_for(directory.path(), &new_id).unwrap();
        let mut inbox = Map::from_iter([(
            "messages".into(),
            json!([{"id":new_id, "text":"a".repeat(MAX_INLINE_BYTES + 1)}]),
        )]);

        assert!(commit(directory.path(), &mut inbox).is_err());
        assert_eq!(
            fs::read_to_string(old_path).unwrap(),
            "previously committed"
        );
        assert!(!new_path.exists());
    }
}
