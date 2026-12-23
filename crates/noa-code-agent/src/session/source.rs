use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

use noa_code_core::file_lock::{FileLock, INHERITED_LOCK_GRACE, LockError};

use super::{
    Replay, SavedSession, Session, SessionResume, copy_prefix, journal, new_session_file,
    private_file, replay, write_record,
};

pub struct SessionSource {
    pub(super) contents: Contents,
    replay: Replay,
}

pub(super) enum Contents {
    Reserved(FileLock),
    Copied { file: File, bytes: Vec<u8> },
}

impl Contents {
    pub(super) fn file(&self) -> &File {
        match self {
            Self::Reserved(file) => file,
            Self::Copied { file, .. } => file,
        }
    }
}

impl SessionSource {
    pub fn storage_identity(&self) -> io::Result<String> {
        journal::file_identity(self.contents.file())
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        let file = private_file(path, OpenOptions::new().read(true))?;
        Self::reserved(path, FileLock::shared_within(file, INHERITED_LOCK_GRACE)?)
    }

    pub fn open_live_fork(path: &Path) -> io::Result<Self> {
        let file = private_file(path, OpenOptions::new().read(true))?;
        match FileLock::try_shared(file) {
            Ok(file) => Self::reserved(path, file),
            Err(LockError::Held(file)) => {
                let mut bytes = Vec::new();
                (&file)
                    .take(file.metadata()?.len())
                    .read_to_end(&mut bytes)?;
                let mut replay = replay(bytes.as_slice(), true)?;
                replay.load_session_time(path, &file);
                Ok(Self {
                    contents: Contents::Copied { file, bytes },
                    replay,
                })
            }
            Err(LockError::Failed(error)) => Err(error),
        }
    }

    fn reserved(path: &Path, file: FileLock) -> io::Result<Self> {
        let mut replay = replay(&*file, false)?;
        replay.load_session_time(path, &file);
        Ok(Self {
            contents: Contents::Reserved(file),
            replay,
        })
    }

    pub fn snapshot(&self) -> &SavedSession {
        &self.replay.snapshot
    }

    pub fn fork(self, path: &Path) -> io::Result<Session> {
        self.fork_for_resume(path)?.activate()
    }

    pub fn fork_for_resume(mut self, path: &Path) -> io::Result<SessionResume> {
        let elapsed_ms = self.replay.snapshot.context.session_duration_ms;
        let mut records = Vec::new();
        if elapsed_ms != 0 {
            records.push(journal::session_time_record(elapsed_ms));
        }
        if self.replay.snapshot.context.advisor_pairing_rejected {
            records.push(journal::advisor_pairing_record(false));
        }
        let file = match self.contents {
            Contents::Copied { bytes, .. } => {
                new_session_file(path, |file| {
                    file.write_all(&bytes[..self.replay.complete_bytes as usize])?;
                    for record in &records {
                        write_record(file, record)?;
                    }
                    file.sync_data()
                })?
                .0
            }
            Contents::Reserved(mut file) => {
                copy_prefix(&mut file, self.replay.complete_bytes, path, &records)?
            }
        };
        self.replay.torn = false;
        self.replay.snapshot.in_use = false;
        self.replay.snapshot.context.advisor_pairing_rejected = false;
        Ok(SessionResume {
            file,
            path: path.to_owned(),
            replay: self.replay,
        })
    }

    pub fn without_persistence(self) -> Session {
        let mut session = self.replay.into_session(None);
        session
            .journal
            .remember_detached_source(self.contents.file());
        session
    }
}
