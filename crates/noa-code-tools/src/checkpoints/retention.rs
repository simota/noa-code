use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use noa_code_core::file_lock::{FileLock, LockError};

use super::storage::{file_lock, no_checkpoint, private_regular, same_file};
use super::target::bound_directory;
use super::{ACTIVITY_BYTES, FileCheckpoints, windows};

impl FileCheckpoints {
    pub fn sweep(&self, retention: Duration) -> io::Result<()> {
        self.sweep_at(retention, SystemTime::now())
    }

    pub(super) fn sweep_at(&self, retention: Duration, now: SystemTime) -> io::Result<()> {
        let _lock = file_lock()?;
        let directory = match self.lock_directory() {
            Ok(directory) => directory,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let root = bound_directory(&directory, &self.directory);
        let mut changed = false;
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let path = entry.path();
            let Some(id) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            if path
                .extension()
                .is_none_or(|extension| extension != "activity")
            {
                continue;
            }
            let Ok(manifest) = Self::location(&root, id) else {
                continue;
            };
            let modified = entry.metadata()?.modified()?;
            if !now
                .duration_since(modified)
                .is_ok_and(|age| age > retention)
            {
                continue;
            }
            let Some(activity) = self.open_activity(&path)? else {
                continue;
            };
            let age = now.duration_since(activity.metadata()?.modified()?);
            if !age.is_ok_and(|age| age > retention) {
                continue;
            }
            let _activity = match FileLock::try_exclusive(activity) {
                Ok(activity) => activity,
                Err(LockError::Held(_)) => continue,
                Err(LockError::Failed(error)) => return Err(error),
            };
            match fs::symlink_metadata(&manifest) {
                Ok(metadata) if private_regular(&metadata) => fs::remove_file(manifest)?,
                Ok(_) => continue,
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            fs::remove_file(&path)?;
            windows::remove_window(&root, id)?;
            changed = true;
        }
        if changed {
            directory.sync_all()?;
        }
        Ok(())
    }

    pub(super) fn open_activity(&self, path: &Path) -> io::Result<Option<File>> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !private_regular(&metadata) || metadata.len() > ACTIVITY_BYTES {
            return Ok(None);
        }
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !same_file(&file.metadata()?, &metadata) {
            return Ok(None);
        }
        let workspace = serde_json::from_reader::<_, PathBuf>((&mut file).take(ACTIVITY_BYTES + 1));
        match workspace {
            Ok(workspace) if self.workspace == workspace => Ok(Some(file)),
            _ => Ok(None),
        }
    }

    pub(super) fn lock_activity(&self, id: &str) -> io::Result<Option<FileLock>> {
        for directory in std::iter::once(&self.directory).chain(&self.read_only_directory) {
            match Self::check_directory(directory) {
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                result => {
                    result?;
                }
            }
            let path = Self::location(directory, id)?.with_extension("activity");
            if let Some(activity) = self.open_activity(&path)? {
                return match FileLock::try_shared(activity) {
                    Ok(activity) => Ok(Some(activity)),
                    Err(LockError::Held(_)) => Err(no_checkpoint()),
                    Err(LockError::Failed(error)) => Err(error),
                };
            }
        }
        Ok(None)
    }
}
