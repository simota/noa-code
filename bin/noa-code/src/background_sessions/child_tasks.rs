use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{DirBuilder, File};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::Instant;
use std::{fs, io};

use noa_code_core::file_lock::{FileLock, LockError};
use serde_json::{Value, json};

use crate::settings;

#[derive(Clone, Copy)]
pub(crate) enum ChildTask {
    Bash,
    Pane,
}

impl ChildTask {
    fn registry(self, run: &Path) -> PathBuf {
        run.join(match self {
            Self::Bash => "bash-workers",
            Self::Pane => "pane-clients",
        })
    }

    fn label(self) -> &'static str {
        match self {
            Self::Bash => "detached Bash worker",
            Self::Pane => "teammate pane client",
        }
    }
}

fn private_task_registry(registry: &Path) -> io::Result<Option<PathBuf>> {
    if let Some(path) = settings::private_directory(registry)?.filter(|path| path == registry) {
        return Ok(Some(path));
    }
    match registry.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
        Ok(_) => Err(io::Error::other("Expected a private child task registry.")),
    }
}

pub(crate) fn register_child_task(
    run: &Path,
    kind: ChildTask,
    key: &OsStr,
    lock: &Path,
) -> io::Result<()> {
    let registry = kind.registry(run);
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&registry)?;
    let registry = private_task_registry(&registry)?
        .ok_or_else(|| io::Error::other("The child task registry disappeared."))?;
    let source = lock.symlink_metadata()?;
    if !source.is_file() || source.mode() & 0o077 != 0 {
        return Err(io::Error::other("Expected a private child task lock."));
    }
    let destination = registry.join(key);
    if matches!(kind, ChildTask::Pane) {
        return settings::replace_object(&destination, &child_lock_record(lock)?);
    }
    match fs::hard_link(lock, &destination) {
        Err(error)
            if error.kind() == io::ErrorKind::AlreadyExists
                && destination.symlink_metadata().is_ok_and(|existing| {
                    (existing.dev(), existing.ino()) == (source.dev(), source.ino())
                }) =>
        {
            Ok(())
        }
        result => result,
    }
}

pub(crate) fn child_lock_record(path: &Path) -> io::Result<serde_json::Map<String, Value>> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.mode() & 0o077 != 0 || !path.is_absolute() {
        return Err(io::Error::other(
            "Expected an absolute private child task lock.",
        ));
    }
    Ok(serde_json::Map::from_iter([
        ("path".into(), json!(path.as_os_str().as_bytes())),
        ("device".into(), json!(meta.dev())),
        ("inode".into(), json!(meta.ino())),
    ]))
}

pub(crate) fn open_recorded_child_lock(record: &Value) -> io::Result<Option<File>> {
    let raw: Vec<u8> = serde_json::from_value(record["path"].clone())?;
    let path = PathBuf::from(OsString::from_vec(raw));
    let expected = record["device"].as_u64().zip(record["inode"].as_u64());
    if !path.is_absolute() || expected.is_none() {
        return Err(io::Error::other("Invalid child task lock record."));
    }
    let before = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !before.is_file()
        || before.mode() & 0o077 != 0
        || Some((before.dev(), before.ino())) != expected
    {
        return Ok(None);
    }
    let lock = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let opened = lock.metadata()?;
    Ok((Some((opened.dev(), opened.ino())) == expected).then_some(lock))
}

fn open_task_registry_lock(entry: fs::DirEntry, kind: ChildTask) -> io::Result<Option<File>> {
    let before = entry.metadata()?;
    if !before.is_file() || before.mode() & 0o077 != 0 {
        return Err(io::Error::other("Expected a private child task lock."));
    }
    let lock = File::open(entry.path())?;
    let opened = lock.metadata()?;
    if (before.dev(), before.ino()) != (opened.dev(), opened.ino()) {
        return Err(io::Error::other("The recorded child task lock changed."));
    }
    match kind {
        ChildTask::Bash => Ok(Some(lock)),
        ChildTask::Pane => open_recorded_child_lock(&serde_json::from_reader(lock)?),
    }
}

pub(super) fn lock_child_tasks(
    run: &Path,
    kind: ChildTask,
    deadline: Instant,
    leases: &mut HashMap<(u64, u64), FileLock>,
) -> io::Result<()> {
    let Some(registry) = private_task_registry(&kind.registry(run))? else {
        return Ok(());
    };
    for entry in fs::read_dir(registry)? {
        let Some(lock) = open_task_registry_lock(entry?, kind)? else {
            continue;
        };
        let meta = lock.metadata()?;
        let std::collections::hash_map::Entry::Vacant(lease) =
            leases.entry((meta.dev(), meta.ino()))
        else {
            continue;
        };
        let wait = deadline.saturating_duration_since(Instant::now());
        lease.insert(
            FileLock::exclusive_within(lock, wait).map_err(|error| match error {
                LockError::Held(_) => io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("A {} is still stopping.", kind.label()),
                ),
                LockError::Failed(error) => error,
            })?,
        );
    }
    Ok(())
}
