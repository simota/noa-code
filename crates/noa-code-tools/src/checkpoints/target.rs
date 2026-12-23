use std::fs::{self, File, Metadata, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use crate::{PermissionMode, permissions::Access};

use super::storage::same_file;
use super::{FILE_BYTES, FileCheckpoints, Original, Snapshot};

impl FileCheckpoints {
    pub(super) fn snapshot(
        &self,
        path: &Path,
        write: bool,
        before: Option<&Snapshot>,
    ) -> io::Result<Option<Snapshot>> {
        let Some(target) = self.target(path, write, before)? else {
            return Ok(None);
        };
        let original = match target.original() {
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::PermissionDenied | ErrorKind::InvalidData
                ) =>
            {
                return Ok(None);
            }
            result => result?,
        };
        Ok(Some(Snapshot {
            parent_device: target.parent.dev(),
            parent_inode: target.parent.ino(),
            write,
            original,
            first: None,
        }))
    }

    pub(super) fn target(
        &self,
        path: &Path,
        write: bool,
        before: Option<&Snapshot>,
    ) -> io::Result<Option<Target>> {
        if !path.is_absolute()
            || path.to_str().is_none()
            || path.components().any(|part| match part {
                Component::Normal(name) => protected_name(&name.to_string_lossy()),
                Component::ParentDir | Component::CurDir => true,
                _ => false,
            })
            || !self.rules.contains_workspace_path(&self.workspace, path)
            || path.starts_with(&self.directory)
            || self
                .read_only_directory
                .as_ref()
                .is_some_and(|directory| path.starts_with(directory))
            || self.protected.covers(path)
            || !self
                .rules
                .permits_tool(if write { "write" } else { "edit" })
            || self
                .rules
                .read_tool_access(&self.workspace, path, path, false)
                != Access::Allow
            || self.rules.sandbox_mode(self.mode) == PermissionMode::ReadOnly
            || self.rules.file_changes(&self.workspace, path, path, write) == Access::Deny
        {
            return Ok(None);
        }
        let (Some(parent_path), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(None);
        };
        let directory = match File::open(parent_path) {
            Ok(directory) => directory,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::PermissionDenied | ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let parent = directory.metadata()?;
        let bound = bound_directory(&directory, parent_path);
        if !parent.is_dir()
            || before.is_some_and(|prior| {
                prior.parent_device != parent.dev() || prior.parent_inode != parent.ino()
            })
            || !bound
                .canonicalize()
                .is_ok_and(|resolved| resolved == parent_path)
            || !fs::metadata(parent_path).is_ok_and(|current| same_file(&current, &parent))
        {
            return Ok(None);
        }
        let target = bound.join(name);
        let metadata = match fs::symlink_metadata(&target) {
            Ok(metadata) if metadata.is_file() && metadata.nlink() == 1 => Some(metadata),
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        Ok(Some(Target {
            _directory: directory,
            parent,
            path: target,
            metadata,
        }))
    }
}

pub(super) struct Target {
    _directory: File,
    parent: Metadata,
    path: PathBuf,
    metadata: Option<Metadata>,
}

impl Target {
    pub(super) fn original(&self) -> io::Result<Option<Original>> {
        let Some(metadata) = &self.metadata else {
            return Ok(None);
        };
        let file = File::open(&self.path)?;
        let actual = file.metadata()?;
        if !same_file(&actual, metadata) || actual.nlink() != 1 || actual.len() > FILE_BYTES {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "file identity or size changed",
            ));
        }
        let mut bytes = Vec::new();
        file.take(FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > FILE_BYTES {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "file exceeds checkpoint size",
            ));
        }
        Ok(Some(Original {
            mode: actual.mode() & 0o777,
            bytes,
        }))
    }

    pub(super) fn install(&self, original: Option<&Original>) -> io::Result<()> {
        match original {
            Some(original) => {
                let directory = self.path.parent().expect("target parent");
                let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
                temporary.write_all(&original.bytes)?;
                temporary
                    .as_file()
                    .set_permissions(Permissions::from_mode(original.mode & 0o777))?;
                self.verify()?;
                if self.metadata.is_some() {
                    temporary.persist(&self.path)?;
                } else {
                    temporary.persist_noclobber(&self.path)?;
                }
            }
            None => {
                self.verify()?;
                fs::remove_file(&self.path)?;
            }
        }
        Ok(())
    }

    fn verify(&self) -> io::Result<()> {
        match fs::symlink_metadata(&self.path) {
            Ok(actual)
                if actual.is_file()
                    && actual.nlink() == 1
                    && self
                        .metadata
                        .as_ref()
                        .is_some_and(|earlier| same_file(&actual, earlier)) =>
            {
                Ok(())
            }
            Err(error) if error.kind() == ErrorKind::NotFound && self.metadata.is_none() => Ok(()),
            _ => Err(io::Error::other("file changed during restoration")),
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn bound_directory(file: &File, _: &Path) -> PathBuf {
    use std::os::fd::AsRawFd;
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn bound_directory(_: &File, path: &Path) -> PathBuf {
    path.to_owned()
}

fn protected_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        ".git" | ".ssh" | ".aws" | ".netrc" | ".env" | ".envrc" | "secrets" | "secret"
    ) || name.starts_with(".env.")
        || name.starts_with("secret-")
        || name.starts_with("secret.")
        || name.starts_with("id_rsa")
        || name.contains("credentials")
        || name.contains("secrets")
        || name.contains("-secret.")
        || [".key", ".pem", ".p12", ".pfx"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}
