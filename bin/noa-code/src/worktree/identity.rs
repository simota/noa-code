use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::command::{git, success};

pub(crate) fn git_directory(path: &Path) -> io::Result<PathBuf> {
    let bytes = success(
        git(path)
            .args(["rev-parse", "--absolute-git-dir"])
            .output()?,
    )?;
    Ok(PathBuf::from(OsStr::from_bytes(
        bytes.strip_suffix(b"\n").unwrap_or(&bytes),
    )))
}

pub(super) fn git_directory_identity(path: &Path) -> io::Result<String> {
    directory_identity(&git_directory(path)?)
}

pub(super) fn checkout_identity(path: &Path) -> io::Result<String> {
    Ok(format!(
        "{}/{}",
        directory_identity(path)?,
        git_directory_identity(path)?
    ))
}

pub(super) fn directory_identity(path: &Path) -> io::Result<String> {
    metadata_identity(&fs::metadata(path)?)
}

pub(crate) fn metadata_identity(meta: &fs::Metadata) -> io::Result<String> {
    let created = meta
        .created()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?;
    Ok(format!(
        "{:x}:{:x}:{:x}",
        meta.dev(),
        meta.ino(),
        created.as_nanos()
    ))
}

pub(super) fn same_directory(path: &Path, expected: &str) -> bool {
    path.canonicalize().is_ok_and(|actual| actual == path)
        && path.symlink_metadata().is_ok_and(|metadata| {
            metadata.is_dir()
                && metadata_identity(&metadata).is_ok_and(|identity| identity == expected)
        })
}
