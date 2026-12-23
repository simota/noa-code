use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::future::Future;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_code_core::file_lock::FileLock;
use serde::{Deserialize, Serialize};

use crate::{PermissionMode, PermissionRules, ProtectedPaths};

mod recording;
mod restore;
mod retention;
mod storage;
mod target;
#[cfg(test)]
mod tests;
mod windows;

use storage::{private_regular, same_file};
use target::bound_directory;

const RETAINED_TURNS: usize = 100;
const FILE_BYTES: u64 = 2 * 1024 * 1024;
const CHECKPOINT_FILES: usize = 1_024;
const CHECKPOINT_BYTES: usize = 16 * 1024 * 1024;
const MANIFEST_BYTES: u64 = 96 * 1024 * 1024;
const ACTIVITY_BYTES: u64 = 64 * 1024;

#[derive(Clone)]
pub struct FileCheckpoints {
    directory: PathBuf,
    read_only_directory: Option<PathBuf>,
    workspace: PathBuf,
    rules: Arc<PermissionRules>,
    mode: PermissionMode,
    protected: ProtectedPaths,
    _temporary: Option<Arc<tempfile::TempDir>>,
}

#[derive(Clone)]
pub struct Checkpoint(Arc<Recording>);

struct Recording {
    store: FileCheckpoints,
    id: String,
    activity: Option<FileLock>,
}

#[derive(Deserialize, Serialize)]
struct Manifest {
    workspace: PathBuf,
    #[serde(default)]
    rolling: bool,
    files: BTreeMap<PathBuf, Snapshot>,
}

#[derive(Deserialize, Serialize)]
struct Snapshot {
    parent_device: u64,
    parent_inode: u64,
    write: bool,
    original: Option<Original>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    first: Option<String>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct Original {
    mode: u32,
    bytes: Vec<u8>,
}

pub struct Restore {
    changes: Vec<(String, Vec<PathBuf>)>,
    _activity: Vec<FileLock>,
}

pub struct Preview {
    pub files: Vec<PathBuf>,
    pub line_changes: Option<(usize, usize)>,
}

#[derive(Default)]
pub struct Restored {
    pub files: usize,
    pub skipped: usize,
}

tokio::task_local! {
    static ACTIVE: Option<Checkpoint>;
}

pub async fn with_checkpoint<T>(
    checkpoint: Option<Checkpoint>,
    work: impl Future<Output = T>,
) -> T {
    ACTIVE.scope(checkpoint, work).await
}

pub(crate) fn current() -> Option<Checkpoint> {
    ACTIVE.try_with(Clone::clone).ok().flatten()
}

impl Restore {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
}

impl Snapshot {
    fn size(&self) -> usize {
        self.original.as_ref().map_or(0, |value| value.bytes.len())
    }
}
