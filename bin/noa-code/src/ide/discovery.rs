use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde_json::Value;

use super::wire;
use crate::{settings, tui};

pub(super) struct Candidate {
    pub(super) name: String,
    pub(super) port: u16,
    pub(super) authorization: wire::HeaderValue,
}

#[cfg(test)]
pub(super) fn candidates(directory: &Path, cwd: &Path) -> io::Result<Vec<Candidate>> {
    candidates_with_validation(directory, cwd, false)
}

pub(super) fn candidates_with_validation(
    directory: &Path,
    cwd: &Path,
    skip_valid_check: bool,
) -> io::Result<Vec<Candidate>> {
    let Some(directory) = settings::private_directory(directory)? else {
        return Ok(Vec::new());
    };
    let mut candidates = fs::read_dir(&directory)?
        .filter_map(Result::ok)
        .filter_map(|entry| candidate(&directory, &entry.path(), cwd, skip_valid_check))
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| (&left.name, left.port).cmp(&(&right.name, right.port)));
    Ok(candidates)
}

fn candidate(
    directory: &Path,
    path: &Path,
    cwd: &Path,
    skip_valid_check: bool,
) -> Option<Candidate> {
    let port = path
        .file_name()?
        .to_str()?
        .strip_suffix(".lock")?
        .parse()
        .ok()?;
    if port == 0 || (!skip_valid_check && fs::symlink_metadata(path).ok()?.mode() & 0o077 != 0) {
        return None;
    }
    let bytes = settings::read_personal_file(path, directory).ok()??;
    let lock: Value = serde_json::from_slice(&bytes).ok()?;
    if !skip_valid_check
        && (lock["transport"] != "ws"
            || !lock["workspaceFolders"].as_array()?.iter().any(|folder| {
                folder
                    .as_str()
                    .map(Path::new)
                    .filter(|path| path.is_absolute())
                    .and_then(|path| path.canonicalize().ok())
                    .is_some_and(|root| cwd.starts_with(&root))
            }))
    {
        return None;
    }
    let token = lock["authToken"].as_str()?.trim();
    if token.is_empty() {
        return None;
    }
    let mut authorization = wire::HeaderValue::from_str(token).ok()?;
    authorization.set_sensitive(true);
    let raw_name = lock["ideName"]
        .as_str()
        .or_else(|| skip_valid_check.then_some("IDE"))?;
    let name = tui::safe_text(raw_name).replace(['\n', '\t'], " ");
    Some(Candidate {
        name,
        port,
        authorization,
    })
}
