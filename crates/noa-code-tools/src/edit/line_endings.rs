use std::io::Read;
use std::path::Path;

use noa_code_core::read_path::check_read_descriptor_path;

use crate::permissions::Access;
use crate::text_encoding::Encoding;

use super::input::ChangeInput;
use super::{FileChange, MAX_LINE_ENDING_NEIGHBORS, MAX_LINE_ENDING_SAMPLE_BYTES};

pub(super) fn new_file_uses_crlf(
    policy: &FileChange,
    cwd: &Path,
    requested: &Path,
    actual: &Path,
    input: &ChangeInput,
) -> bool {
    matches!(input, ChangeInput::Write(write)
        if write.content.contains('\n') && !write.content.contains("\r\n"))
        && directory_uses_crlf(policy, cwd, requested, actual).unwrap_or(false)
}

fn directory_uses_crlf(
    policy: &FileChange,
    cwd: &Path,
    requested: &Path,
    actual: &Path,
) -> Option<bool> {
    let parent = actual.parent()?;
    let requested_parent = requested.parent()?;
    if !policy.rules.contains_workspace_path(cwd, parent)
        || policy
            .rules
            .read_tool_access(cwd, requested_parent, parent, true)
            != Access::Allow
    {
        return None;
    }
    let entries: Vec<_> = std::fs::read_dir(parent)
        .ok()?
        .take(MAX_LINE_ENDING_NEIGHBORS + 1)
        .collect::<Result<_, _>>()
        .ok()?;
    if entries.len() > MAX_LINE_ENDING_NEIGHBORS {
        return None;
    }
    let mut matching_extension = None;
    let mut other_extensions = None;
    for entry in entries {
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b".")
            || !entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            continue;
        }
        let candidate = entry.path();
        let alias = requested_parent.join(name);
        let Some(crlf) = sample_line_endings(policy, cwd, &alias, &candidate) else {
            continue;
        };
        let group = if candidate.extension() == actual.extension() {
            &mut matching_extension
        } else {
            &mut other_extensions
        };
        *group = Some(group.unwrap_or(true) && crlf);
    }
    matching_extension.or(other_extensions)
}

fn sample_line_endings(
    policy: &FileChange,
    cwd: &Path,
    requested: &Path,
    actual: &Path,
) -> Option<bool> {
    if policy.protected.covers(requested)
        || policy.protected.covers(actual)
        || policy.rules.read_tool_access(cwd, requested, actual, false) != Access::Allow
    {
        return None;
    }
    let (file, _) = policy.rules.open_workspace_file(cwd, actual, &[]).ok()?;
    check_read_descriptor_path(&file, actual).ok()?;
    if actual.canonicalize().ok().as_deref() != Some(actual) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_LINE_ENDING_SAMPLE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let truncated = bytes.len() as u64 > MAX_LINE_ENDING_SAMPLE_BYTES;
    bytes.truncate(MAX_LINE_ENDING_SAMPLE_BYTES as usize);
    Encoding::sample_crlf(&bytes, truncated).ok().flatten()
}
