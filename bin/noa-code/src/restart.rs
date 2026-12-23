use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

static REQUESTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn request() {
    REQUESTED.store(true, Ordering::Release);
}

pub(crate) fn requested() -> bool {
    REQUESTED.load(Ordering::Acquire)
}

pub(crate) fn arguments(transcript: &Path) -> [OsString; 2] {
    let target = crate::managed_sessions::id_from_transcript(transcript)
        .map_or_else(|| transcript.as_os_str().to_owned(), OsString::from);
    ["--resume".into(), target]
}

pub(crate) fn exec(transcript: &Path) -> io::Error {
    match std::env::current_exe() {
        Ok(program) => crate::tui::command_output::replace_process(
            std::process::Command::new(program).args(arguments(transcript)),
        ),
        Err(error) => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_resumes_the_managed_session_id_or_the_transcript_path() {
        let id = "123e4567-e89b-12d3-a456-426614174000";
        let managed = Path::new("/state").join(id).join("interactive.jsonl");
        assert_eq!(arguments(&managed), ["--resume", id].map(OsString::from));
        let saved = Path::new("/work/notes.jsonl");
        assert_eq!(
            arguments(saved),
            ["--resume", "/work/notes.jsonl"].map(OsString::from)
        );
        assert!(!requested());
        request();
        assert!(requested());
    }
}
