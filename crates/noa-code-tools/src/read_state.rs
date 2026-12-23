use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::Metadata;
use std::future::Future;
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use noa_code_core::read_path::open_canonical_regular_file;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::permissions::{Access, PermissionRules};
use crate::text_encoding::Encoding;

const COMPACTED_FILE_COUNT: usize = 5;
const COMPACTED_FILE_BYTES: usize = 5_000 * 4;

#[derive(Clone, Default)]
pub struct ReadState(Arc<Mutex<History>>);

tokio::task_local! {
    static CURRENT: Option<ReadState>;
}

pub async fn with_read_state<T>(state: Option<ReadState>, work: impl Future<Output = T>) -> T {
    CURRENT.scope(state, work).await
}

pub(crate) fn current() -> Option<ReadState> {
    CURRENT.try_with(Clone::clone).ok().flatten()
}

#[derive(Default)]
struct History {
    generation: u64,
    files: BTreeMap<PathBuf, (ReadObservation, bool)>,
    implicit_reads: bool,
    read_tool_available: bool,
    read_context_tokens: Option<usize>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileStamp {
    device: u64,
    inode: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

#[derive(Serialize, Deserialize)]
struct ReadObservation {
    #[serde(flatten)]
    stamp: FileStamp,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reference_only: bool,
}

#[derive(PartialEq, Eq)]
pub(crate) enum ChangeRead {
    CurrentOrUnread,
    ChangedSinceRead,
}

impl FileStamp {
    pub(crate) fn new(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            mtime: (metadata.mtime(), metadata.mtime_nsec()),
            ctime: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

impl ReadState {
    pub fn from_snapshot(reader: impl Read) -> io::Result<Self> {
        Ok(Self(Arc::new(Mutex::new(History {
            files: file_reads(serde_json::from_reader(reader)?),
            ..History::default()
        }))))
    }

    pub fn snapshot(&self) -> io::Result<Vec<Value>> {
        let history = self.0.lock().expect("file read state");
        history
            .files
            .iter()
            .map(|(path, (stamp, complete))| {
                serde_json::to_value((path.as_os_str().as_bytes(), stamp, complete))
                    .map_err(io::Error::from)
            })
            .collect()
    }

    pub fn restore_snapshot(&self, snapshot: &Value) -> io::Result<()> {
        let files = file_reads(Deserialize::deserialize(snapshot)?);
        let mut history = self.0.lock().expect("file read state");
        history.generation = history.generation.wrapping_add(1);
        history.files = files;
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.0.lock().expect("file read state").files.is_empty()
    }

    pub fn write_snapshot(&self, writer: impl Write) -> io::Result<()> {
        let history = self.0.lock().expect("file read state");
        let files: Vec<_> = history
            .files
            .iter()
            .map(|(path, (stamp, complete))| (path.as_os_str().as_bytes(), stamp, complete))
            .collect();
        serde_json::to_writer(writer, &files)?;
        Ok(())
    }

    pub fn generation(&self) -> u64 {
        self.0.lock().expect("file read state").generation
    }

    pub fn clear(&self) {
        let mut state = self.0.lock().expect("file read state");
        state.generation = state.generation.wrapping_add(1);
        state.files.clear();
    }

    pub fn set_implicit_reads(&self, allow: bool) {
        self.0.lock().expect("file read state").implicit_reads = allow;
    }

    pub fn set_read_tool_available(&self, available: bool) {
        self.0.lock().expect("file read state").read_tool_available = available;
    }

    pub fn set_read_context_tokens(&self, tokens: Option<usize>) {
        self.0.lock().expect("file read state").read_context_tokens = tokens;
    }

    pub(crate) async fn compaction_context(
        &self,
        rules: &PermissionRules,
        cwd: &Path,
    ) -> Vec<String> {
        let (generation, paths) = {
            let history = self.0.lock().expect("file read state");
            (
                history.generation,
                history
                    .files
                    .iter()
                    .map(|(path, (read, _))| (path.clone(), read.reference_only))
                    .collect::<Vec<_>>(),
            )
        };
        let allows_read = |path: &Path| {
            path.is_absolute()
                && rules.permits_tool("read")
                && rules.read_tool_access(cwd, path, path, false) == Access::Allow
        };
        let mut files = Vec::new();
        for (path, reference_only) in paths.into_iter().filter(|(path, _)| allows_read(path)) {
            if let Ok(metadata) = tokio::fs::symlink_metadata(&path).await
                && metadata.is_file()
            {
                files.push((FileStamp::new(&metadata).mtime, path, reference_only));
            }
        }
        files.sort_unstable_by(|(left_time, left_path, _), (right_time, right_path, _)| {
            right_time
                .cmp(left_time)
                .then_with(|| left_path.cmp(right_path))
        });
        let mut context = Vec::new();
        for (_, path, reference_only) in files {
            if !allows_read(&path) {
                continue;
            }
            let entry = tokio::task::spawn_blocking({
                let path = path.clone();
                move || compacted_file(&path, reference_only)
            })
            .await
            .ok()
            .and_then(Result::ok);
            if let Some(entry) = entry
                && allows_read(&path)
            {
                context.push(entry);
                if context.len() == COMPACTED_FILE_COUNT {
                    break;
                }
            }
        }
        if self.generation() != generation {
            context.clear();
        }
        context
    }

    pub(crate) fn read_context_tokens(&self) -> Option<usize> {
        self.0.lock().expect("file read state").read_context_tokens
    }

    pub(crate) fn reserve_read_context_tokens(&self, tokens: usize, fallback: usize) -> bool {
        let mut state = self.0.lock().expect("file read state");
        let available = state.read_context_tokens.get_or_insert(fallback);
        let Some(remaining) = available.checked_sub(tokens) else {
            return false;
        };
        *available = remaining;
        true
    }

    pub fn seed(&self, generation: u64, path: PathBuf, metadata: &Metadata, mtime: i64) {
        let disk_mtime =
            i128::from(metadata.mtime()) * 1000 + i128::from(metadata.mtime_nsec()) / 1_000_000;
        if metadata.is_file() && disk_mtime <= i128::from(mtime) {
            self.record(generation, path, FileStamp::new(metadata), true);
        }
    }

    pub(crate) fn record(&self, generation: u64, path: PathBuf, stamp: FileStamp, complete: bool) {
        let mut state = self.0.lock().expect("file read state");
        if generation != state.generation {
            return;
        }
        state
            .files
            .entry(path)
            .and_modify(|(read, was_complete)| {
                if read.reference_only || read.stamp != stamp || complete {
                    read.stamp = stamp.clone();
                    read.reference_only = false;
                    *was_complete = complete;
                }
            })
            .or_insert((
                ReadObservation {
                    stamp,
                    reference_only: false,
                },
                complete,
            ));
    }

    pub(crate) fn record_reference(&self, generation: u64, path: PathBuf, stamp: FileStamp) {
        let mut state = self.0.lock().expect("file read state");
        if generation == state.generation {
            state.files.entry(path).or_insert((
                ReadObservation {
                    stamp,
                    reference_only: true,
                },
                false,
            ));
        }
    }

    pub(crate) fn check_change(
        &self,
        path: &Path,
        stamp: &FileStamp,
        can_read: bool,
        checks_old_text: bool,
    ) -> Result<ChangeRead, &'static str> {
        let state = self.0.lock().expect("file read state");
        let implicit = state.implicit_reads && state.read_tool_available && can_read;
        let seen = state
            .files
            .get(path)
            .filter(|(read, _)| !read.reference_only);
        match seen {
            Some((seen, true)) if &seen.stamp == stamp => Ok(ChangeRead::CurrentOrUnread),
            Some((_, true)) if implicit && checks_old_text => Ok(ChangeRead::ChangedSinceRead),
            Some((_, true)) => {
                Err("File changed since it was read. Read it again before changing it.")
            }
            Some((_, false)) => Err("File has not been fully read. Read it before changing it."),
            None if implicit => Ok(ChangeRead::CurrentOrUnread),
            None => Err("File has not been read yet. Read it before changing it."),
        }
    }
}

fn compacted_file(path: &Path, reference_only: bool) -> io::Result<String> {
    let reference = || format!("Referenced file {path:?}");
    let file = open_canonical_regular_file(path)?;
    if reference_only {
        return Ok(reference());
    }
    let before = FileStamp::new(&file.metadata()?);
    if before.size > (2 * COMPACTED_FILE_BYTES) as u64 {
        return Ok(reference());
    }
    let mut bytes = Vec::new();
    (&file)
        .take((2 * COMPACTED_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if before != FileStamp::new(&file.metadata()?) {
        return Ok(reference());
    }
    if bytes.len() <= 2 * COMPACTED_FILE_BYTES
        && let Ok((text, _)) = Encoding::decode(bytes)
        && text.len() <= COMPACTED_FILE_BYTES
    {
        return Ok(format!("Read {path:?}\n{text}"));
    }
    Ok(reference())
}

fn file_reads(
    files: Vec<(Vec<u8>, ReadObservation, bool)>,
) -> BTreeMap<PathBuf, (ReadObservation, bool)> {
    files
        .into_iter()
        .map(|(path, stamp, complete)| (PathBuf::from(OsString::from_vec(path)), (stamp, complete)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn referenced_media_survives_snapshot_without_counting_as_an_edit_read() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().canonicalize().unwrap();
        let document = cwd.join("document.pdf");
        let note = cwd.join("note.txt");
        std::fs::write(&document, "%PDF-1.4\nASCII body").unwrap();
        std::fs::write(&note, "Legacy text read").unwrap();
        let document_stamp = FileStamp::new(&document.metadata().unwrap());
        let note_stamp = FileStamp::new(&note.metadata().unwrap());
        let reads = ReadState::default();
        reads
            .restore_snapshot(&serde_json::json!([[
                note.as_os_str().as_bytes(),
                &note_stamp,
                true
            ]]))
            .unwrap();
        reads.record_reference(reads.generation(), document.clone(), document_stamp.clone());
        reads.record_reference(reads.generation(), note.clone(), note_stamp.clone());
        let mut snapshot = Vec::new();
        reads.write_snapshot(&mut snapshot).unwrap();
        let old_reads: Vec<(Vec<u8>, FileStamp, bool)> = serde_json::from_slice(&snapshot).unwrap();
        assert_eq!(
            old_reads
                .iter()
                .map(|(_, _, complete)| *complete)
                .collect::<Vec<_>>(),
            [false, true]
        );
        let reads = ReadState::from_snapshot(snapshot.as_slice()).unwrap();
        let context = reads
            .compaction_context(&PermissionRules::default(), &cwd)
            .await;
        assert!(context.contains(&format!("Referenced file {document:?}")));
        assert!(context.contains(&format!("Read {note:?}\nLegacy text read")));
        assert_eq!(
            reads
                .check_change(&document, &document_stamp, true, true)
                .err(),
            Some("File has not been read yet. Read it before changing it.")
        );
        assert!(reads.check_change(&note, &note_stamp, true, true).is_ok());
        reads.record(
            reads.generation(),
            document.clone(),
            document_stamp.clone(),
            true,
        );
        assert!(
            reads
                .check_change(&document, &document_stamp, true, true)
                .is_ok()
        );
    }
}
