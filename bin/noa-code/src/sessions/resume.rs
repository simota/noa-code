use std::io;
use std::path::Path;

use super::Entry;
use crate::managed_sessions::id_from_transcript;

pub(crate) const RESUME_HINT_COMMAND: &str = "CLAUDE_CODE_RESUME_HINT_COMMAND";

pub(crate) fn resume_hint(command: Option<&str>, transcript: &Path) -> Option<String> {
    let target = match id_from_transcript(transcript) {
        Some(id) => id,
        None => {
            let path = transcript.to_str()?;
            format!("'{}'", path.replace('\'', "'\\''"))
        }
    };
    let command = command
        .filter(|name| {
            let word = |ch: char| ch.is_ascii_alphanumeric() || ch == '_';
            name.starts_with(word) && name.chars().all(|ch| word(ch) || ch == '-')
        })
        .unwrap_or("noa-code");
    Some(format!(
        "Resume this session with:\n{command} --resume {target}"
    ))
}

pub(crate) fn resume_command(entry: &Entry) -> io::Result<String> {
    let id = id_from_transcript(&entry.path);
    let cwd = entry.saved.config.cwd.to_str();
    let target = id.as_deref().or_else(|| entry.path.to_str());
    let (Some(cwd), Some(target)) = (cwd, target) else {
        return Err(io::Error::other(
            "Cannot copy a resume command for a non-UTF-8 path.",
        ));
    };
    let quote = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
    Ok(format!(
        "cd -- {} && noa-code --resume {}",
        quote(cwd),
        quote(target)
    ))
}
