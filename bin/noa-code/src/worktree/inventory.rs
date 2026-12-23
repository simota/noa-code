use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::SUBAGENT_LOCK;
use super::command::{git, success};
use super::repository::Repository;

pub fn location(path: &Path) -> Option<&Path> {
    path.ancestors().find(|candidate| {
        candidate.parent().is_some_and(|parent| {
            parent.file_name() == Some(OsStr::new("worktrees"))
                && parent.parent().and_then(Path::file_name) == Some(OsStr::new(".claude"))
        })
    })
}

pub fn verify_location(path: &Path) -> io::Result<Option<PathBuf>> {
    let Some(expected) = location(path) else {
        return Ok(None);
    };
    let repository = Repository::open(expected)?;
    if repository.checkout != expected
        || expected.parent() != Some(repository.main.join(".claude/worktrees").as_path())
        || !repository.registered.contains(&repository.checkout)
        || expected.canonicalize()? != expected
    {
        return Err(io::Error::other(
            "the saved worktree is no longer a separate Git checkout",
        ));
    }
    let records = worktree_list(&repository.main)?;
    if registration(&records, expected).is_some_and(|mut fields| {
        fields.any(|field| {
            field
                .strip_prefix(b"locked ")
                .is_some_and(|reason| reason.starts_with(SUBAGENT_LOCK.as_bytes()))
        })
    }) {
        return Err(io::Error::other(
            "the worktree is reserved for an active noa-code subagent",
        ));
    }
    Ok(Some(repository.checkout))
}

pub(super) fn directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(io::Error::other(format!(
            "{} must be a directory without symlinks",
            path.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn registered(cwd: &Path) -> io::Result<Vec<PathBuf>> {
    let output = worktree_list(cwd)?;
    Ok(output
        .split(|byte| *byte == 0)
        .filter_map(|line| line.strip_prefix(b"worktree "))
        .map(|path| PathBuf::from(OsStr::from_bytes(path)))
        .collect())
}

pub(super) fn worktree_list(cwd: &Path) -> io::Result<Vec<u8>> {
    success(
        git(cwd)
            .args(["worktree", "list", "--porcelain", "-z"])
            .output()?,
    )
}

pub(super) fn registration<'a>(
    records: &'a [u8],
    path: &Path,
) -> Option<impl Iterator<Item = &'a [u8]>> {
    let mut rows = records.split(|byte| *byte == 0);
    rows.find(|row| row.strip_prefix(b"worktree ") == Some(path.as_os_str().as_bytes()))?;
    Some(rows.take_while(|row| !row.is_empty()))
}

pub(super) fn revision(cwd: &Path, reference: &str) -> io::Result<Option<String>> {
    let output = git(cwd)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{reference}^{{commit}}"),
        ])
        .output()?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    let value = success(output)?;
    let text = std::str::from_utf8(&value)
        .map_err(io::Error::other)?
        .trim();
    if !matches!(text.len(), 40 | 64) || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(io::Error::other("Git returned an invalid object ID"));
    }
    Ok(Some(text.to_owned()))
}
