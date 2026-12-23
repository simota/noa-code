use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::edit::FILE_CHANGES;
use noa_code_core::file_lock::FileLock;

use super::{
    CHECKPOINT_BYTES, CHECKPOINT_FILES, FILE_BYTES, FileCheckpoints, MANIFEST_BYTES, Manifest,
    Snapshot,
};

impl FileCheckpoints {
    pub(super) fn check_directory(directory: &Path) -> io::Result<Metadata> {
        let meta = fs::symlink_metadata(directory)?;
        if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("checkpoint directory must be private"));
        }
        Ok(meta)
    }

    pub(super) fn lock_directory(&self) -> io::Result<FileLock> {
        Self::lock_at(&self.directory)
    }

    pub(super) fn lock_at(path: &Path) -> io::Result<FileLock> {
        let metadata = Self::check_directory(path)?;
        let directory = File::open(path)?;
        if !same_file(&directory.metadata()?, &metadata) {
            return Err(io::Error::other(
                "checkpoint directory changed while opening",
            ));
        }
        FileLock::exclusive(directory)
    }

    pub(super) fn location(directory: &Path, id: &str) -> io::Result<PathBuf> {
        if id.len() != 36
            || !id.bytes().enumerate().all(|(i, byte)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    byte == b'-'
                } else {
                    byte.is_ascii_hexdigit()
                }
            })
        {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "invalid file checkpoint ID",
            ));
        }
        Ok(directory.join(format!("{id}.json")))
    }

    pub(super) fn load(&self, id: &str) -> io::Result<Option<Manifest>> {
        let current = self.load_from(&self.directory, id)?;
        if current.is_none()
            && let Some(directory) = &self.read_only_directory
        {
            return self.load_from(directory, id);
        }
        Ok(current)
    }

    pub(super) fn load_from(&self, directory: &Path, id: &str) -> io::Result<Option<Manifest>> {
        match Self::check_directory(directory) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            result => {
                result?;
            }
        }
        let path = Self::location(directory, id)?;
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !private_regular(&metadata) || metadata.len() > MANIFEST_BYTES {
            return Err(io::Error::other("invalid private file checkpoint"));
        }
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !same_file(&file.metadata()?, &metadata) {
            return Err(io::Error::other("file checkpoint changed while opening"));
        }
        let snapshot: Manifest =
            serde_json::from_reader(io::BufReader::new(file.take(MANIFEST_BYTES + 1)))
                .map_err(|_| io::Error::other("invalid file checkpoint data"))?;
        if snapshot.workspace != self.workspace
            || snapshot.files.len() > CHECKPOINT_FILES
            || snapshot
                .files
                .values()
                .any(|file| file.size() as u64 > FILE_BYTES)
            || snapshot.files.values().map(Snapshot::size).sum::<usize>() > CHECKPOINT_BYTES
        {
            return Err(io::Error::other("invalid checkpoint workspace or size"));
        }
        Ok(Some(snapshot))
    }

    pub(super) fn save(&self, path: &Path, manifest: &Manifest, replace: bool) -> io::Result<()> {
        Self::check_directory(&self.directory)?;
        let mut temporary = tempfile::NamedTempFile::new_in(&self.directory)?;
        {
            let mut writer = io::BufWriter::new(temporary.as_file_mut());
            serde_json::to_writer(&mut writer, manifest)?;
            writer.flush()?;
        }
        temporary.as_file().sync_data()?;
        if replace {
            temporary.persist(path)?;
        } else {
            temporary.persist_noclobber(path)?;
        }
        File::open(&self.directory)?.sync_all()
    }
}

pub(super) fn same_file(left: &Metadata, right: &Metadata) -> bool {
    left.ino() == right.ino() && left.dev() == right.dev()
}

pub(super) fn private_regular(metadata: &Metadata) -> bool {
    metadata.is_file() && metadata.nlink() == 1 && metadata.permissions().mode() & 0o077 == 0
}

pub(super) fn file_lock() -> io::Result<std::sync::MutexGuard<'static, ()>> {
    FILE_CHANGES
        .lock()
        .map_err(|_| io::Error::other("file change lock is poisoned"))
}

pub(super) fn no_checkpoint() -> io::Error {
    io::Error::new(
        ErrorKind::NotFound,
        "No file checkpoint found for this message.",
    )
}
