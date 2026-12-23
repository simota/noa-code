use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::UNIX_EPOCH;

use noa_code_core::Message;
use noa_code_core::file_lock::FileLock;
use serde_json::Value;

use super::{Record, name_record};
use crate::session::{copy_prefix, normalize_session_name, private_file, write};

pub struct SessionLogPosition {
    pub path: PathBuf,
    pub identity: String,
    pub offset: u64,
}

impl SessionLogPosition {
    pub fn contains_turn_context(&self, mut matches: impl FnMut(&str) -> bool) -> io::Result<bool> {
        let mut file = match private_file(&self.path, std::fs::OpenOptions::new().read(true)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        if file_identity(&file)? != self.identity {
            return Ok(false);
        }
        let end = file.metadata()?.len();
        if end <= self.offset {
            return Ok(false);
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut input = BufReader::new(file.take(end - self.offset));
        let mut line = Vec::new();
        loop {
            line.clear();
            input.read_until(b'\n', &mut line)?;
            if line.last() != Some(&b'\n') {
                return Ok(false);
            }
            let row: Value = serde_json::from_slice(&line)?;
            let record = if row.get("conversation_rewind").is_some() {
                row["continuation"]
                    .as_array()
                    .and_then(|records| records.last())
                    .unwrap_or(&row)
            } else {
                &row
            };
            if record["turn_context"] == true
                && record["message"]["role"] == "user"
                && record["message"]["blocks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|block| {
                        block["type"] == "text" && block["text"].as_str().is_some_and(&mut matches)
                    })
            {
                return Ok(true);
            }
        }
    }
}

pub(super) enum Storage {
    Memory(Vec<Record>),
    File(JournalFile, PathBuf),
    Detached {
        archived: Vec<Message>,
        source_identity: Option<String>,
    },
}

#[derive(Clone)]
pub(super) struct JournalFile(pub(super) Arc<Mutex<JournalWriter>>);

pub(super) struct JournalWriter {
    pub(super) file: FileLock,
    pub(super) failed: bool,
    pub(super) name: Option<String>,
}

impl JournalWriter {
    fn new(file: FileLock, name: Option<String>) -> Self {
        Self {
            file,
            failed: false,
            name,
        }
    }

    pub(super) fn writable(&mut self) -> io::Result<&mut File> {
        if self.failed {
            return Err(io::Error::other("session journal write failed previously"));
        }
        Ok(&mut self.file)
    }
}

impl JournalFile {
    pub(super) fn new(file: FileLock, name: Option<String>) -> Self {
        Self(Arc::new(Mutex::new(JournalWriter::new(file, name))))
    }

    pub(super) fn copy_to(
        &self,
        path: &Path,
        records: &[Value],
        branch: Option<&str>,
    ) -> io::Result<()> {
        let mut writer = self.lock();
        let source = writer.writable()?;
        let length = source.metadata()?.len();
        let file = copy_prefix(source, length, path, records)?;
        let name = branch.map(str::to_owned).or_else(|| writer.name.take());
        *writer = JournalWriter::new(file, name);
        Ok(())
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, JournalWriter> {
        self.0.lock().expect("session file")
    }

    pub(super) fn write(&self, value: &Value) -> io::Result<()> {
        let mut writer = self.lock();
        let result = write(writer.writable()?, value);
        writer.failed = result.is_err();
        result
    }

    pub(super) fn rename(&self, name: &str) -> io::Result<()> {
        let name = normalize_session_name(name)?;
        let mut writer = self.lock();
        if writer.name.as_deref() != Some(&name) {
            let result = write(writer.writable()?, &name_record(&name));
            writer.failed = result.is_err();
            result?;
            writer.name = Some(name);
        }
        Ok(())
    }
}

pub(in crate::session) fn file_identity(file: &File) -> io::Result<String> {
    let meta = file.metadata()?;
    let created = meta
        .created()?
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    Ok(format!(
        "{:x}-{:x}-{:x}",
        meta.dev(),
        meta.ino(),
        created.as_nanos()
    ))
}
