use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use noa_code_agent::Session;

use super::saved_transcript;

pub(crate) fn write_private(path: &Path, text: &str) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_data()
}

pub(crate) fn export(session: &Path, output: Option<&Path>) -> Result<(), String> {
    let saved = Session::read(session)
        .map_err(|error| format!("cannot read {}: {error}", session.display()))?;
    let text = saved_transcript(&saved);
    match output {
        Some(path) => write_private(path, &text)
            .map_err(|error| format!("cannot write {}: {error}", path.display())),
        None => io::stdout()
            .lock()
            .write_all(text.as_bytes())
            .map_err(|error| error.to_string()),
    }
}
