use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::LocalKey;

use super::attach::Frames;
use super::{links, pull_requests};
use crate::tui;

pub(super) struct Cached<T> {
    identity: (u64, u64),
    length: u64,
    changed: (i64, i64),
    record: Option<T>,
}

type Cache<T> = RefCell<HashMap<PathBuf, Cached<T>>>;

thread_local! {
    pub(super) static SESSION_NAMES: Cache<String> = RefCell::default();
    pub(super) static SEARCH_TRANSCRIPTS: Cache<Arc<links::Transcript>> = RefCell::default();
    pub(super) static FOCUSED_TRANSCRIPTS: Cache<Arc<tui::transcript::FocusContent>> = RefCell::default();
    pub(super) static LINKED_REQUESTS: Cache<Arc<pull_requests::Requests>> = RefCell::default();
    pub(super) static QUEUED_PROMPTS: Cache<Arc<links::Prompt>> = RefCell::default();
    pub(super) static MAIN_AGENTS: Cache<String> = RefCell::default();
}

pub(super) fn cached_record<T: Clone + 'static>(
    path: PathBuf,
    cache: &'static LocalKey<Cache<T>>,
    read: impl FnOnce(&Path) -> io::Result<Option<T>>,
) -> io::Result<Option<T>> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("Expected a regular session record."));
    }
    let identity = (meta.dev(), meta.ino());
    let length = meta.len();
    let changed = (meta.ctime(), meta.ctime_nsec());
    cache.with_borrow_mut(|cache| {
        if let Some(found) = cache.get(&path)
            && (found.identity, found.length, found.changed) == (identity, length, changed)
        {
            return Ok(found.record.clone());
        }
        let record = read(&path)?;
        cache.insert(
            path,
            Cached {
                identity,
                length,
                changed,
                record: record.clone(),
            },
        );
        Ok(record)
    })
}

pub(super) fn input_first_prompt(path: &Path) -> io::Result<Option<Arc<links::Prompt>>> {
    Ok(input_first_text(path)?.map(|text| Arc::new(links::Prompt::new(&text))))
}

pub(crate) fn input_first_text(path: &Path) -> io::Result<Option<String>> {
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::other(
            "Expected a private background input file.",
        ));
    }
    let mut frames = Frames::new(file);
    while let Some(frame) = frames.next()? {
        if frame["type"] == "user"
            && frame["message"]["role"] == "user"
            && let Some(prompt) = frame["noa_clipboard"]["text"]
                .as_str()
                .or_else(|| frame["message"]["content"].as_str())
            && !prompt.trim().is_empty()
        {
            return Ok(Some(prompt.to_owned()));
        }
    }
    Ok(None)
}
