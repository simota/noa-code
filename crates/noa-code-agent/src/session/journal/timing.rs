use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Instant;

use serde_json::Value;

use super::{JournalFile, Storage, file_identity};
use crate::{
    SessionJournal,
    session::{invalid, new_session_file, private_file, write},
};

#[derive(Clone, Copy)]
pub struct SessionTimer {
    started: Instant,
    previous_ms: u64,
}

impl SessionTimer {
    pub fn elapsed_ms(self) -> u64 {
        self.elapsed_at(Instant::now())
    }

    pub(super) fn elapsed_at(self, now: Instant) -> u64 {
        let elapsed = now.saturating_duration_since(self.started).as_millis();
        self.previous_ms
            .saturating_add(u64::try_from(elapsed).unwrap_or(u64::MAX))
    }
}

pub struct SessionTimeRecorder {
    timer: SessionTimer,
    checkpoint: Weak<Mutex<SessionTimeCheckpoint>>,
}

impl SessionTimeRecorder {
    pub fn record(&self) -> io::Result<bool> {
        self.record_at(Instant::now())
    }

    pub(super) fn record_at(&self, now: Instant) -> io::Result<bool> {
        let Some(checkpoint) = self.checkpoint.upgrade() else {
            return Ok(false);
        };
        checkpoint
            .lock()
            .expect("session time checkpoint")
            .record(self.timer.elapsed_at(now))?;
        Ok(true)
    }
}

pub(super) struct SessionTiming {
    timer: SessionTimer,
    checkpoint: Arc<Mutex<SessionTimeCheckpoint>>,
}

impl SessionTiming {
    pub(super) fn checkpoint(
        timing: Option<&Self>,
        recorded_ms: u64,
    ) -> io::Result<(Option<MutexGuard<'_, SessionTimeCheckpoint>>, u64)> {
        Ok(match timing.map(Self::lock_and_record).transpose()? {
            Some((checkpoint, elapsed_ms)) => (Some(checkpoint), elapsed_ms),
            None => (None, recorded_ms),
        })
    }

    pub(super) fn lock_and_record(
        &self,
    ) -> io::Result<(MutexGuard<'_, SessionTimeCheckpoint>, u64)> {
        let mut checkpoint = self.checkpoint.lock().expect("session time checkpoint");
        let elapsed = self.timer.elapsed_ms();
        checkpoint.record(elapsed)?;
        let elapsed = elapsed.max(checkpoint.persisted_ms);
        Ok((checkpoint, elapsed))
    }
}

impl Drop for SessionTiming {
    fn drop(&mut self) {
        let mut checkpoint = self.checkpoint.lock().expect("session time checkpoint");
        if let Err(error) = checkpoint.record(self.timer.elapsed_ms()) {
            eprintln!("Cannot save session duration: {error}");
        }
        checkpoint.file = None;
    }
}

pub(super) struct SessionTimeCheckpoint {
    pub(super) file: Option<(JournalFile, PathBuf)>,
    pub(super) persisted_ms: u64,
}

impl SessionTimeCheckpoint {
    fn record(&mut self, elapsed_ms: u64) -> io::Result<()> {
        if elapsed_ms > self.persisted_ms
            && let Some((file, path)) = &self.file
        {
            let identity = file_identity(&file.lock().file)?;
            write_session_time(path, &identity, elapsed_ms)?;
            self.persisted_ms = elapsed_ms;
        }
        Ok(())
    }
}

pub(in crate::session) fn session_time_record(elapsed_ms: u64) -> Value {
    serde_json::json!({"session_duration_ms":elapsed_ms})
}

const SESSION_TIME_SUFFIX: &str = ".duration.json";

pub(super) fn session_time_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .expect("transcript filename")
        .to_os_string();
    name.push(SESSION_TIME_SUFFIX);
    path.with_file_name(name)
}

pub fn session_time_transcript(path: &Path) -> Option<PathBuf> {
    let name = path
        .file_name()?
        .to_str()?
        .strip_suffix(SESSION_TIME_SUFFIX)?;
    (!name.is_empty()).then(|| path.with_file_name(name))
}

fn write_session_time(path: &Path, identity: &str, elapsed_ms: u64) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let destination = session_time_path(path);
    let value = serde_json::json!({"transcript":identity,"session_duration_ms":elapsed_ms});
    loop {
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = destination.with_file_name(format!(
            ".noa-session-time-{}-{next}.tmp",
            std::process::id()
        ));
        match new_session_file(&temp, |file| write(file, &value)) {
            Ok((_file, ())) => {
                std::fs::rename(&temp, &destination).inspect_err(|_| {
                    let _ = std::fs::remove_file(&temp);
                })?;
                let parent = destination
                    .parent()
                    .filter(|path| !path.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
                return File::open(parent)?.sync_all();
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

pub(in crate::session) fn read_session_time(path: &Path, transcript: &File) -> io::Result<u64> {
    let file = match private_file(
        &session_time_path(path),
        std::fs::OpenOptions::new().read(true),
    ) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let record: Value = serde_json::from_reader(file)?;
    if record["transcript"] != file_identity(transcript)? {
        return Ok(0);
    }
    record["session_duration_ms"]
        .as_u64()
        .ok_or_else(|| invalid("invalid session duration"))
}

impl SessionJournal {
    pub fn begin_session_timing(&mut self) -> SessionTimeRecorder {
        self.begin_session_timing_at(Instant::now())
    }

    pub(super) fn begin_session_timing_at(&mut self, started: Instant) -> SessionTimeRecorder {
        let timing = self.timing.get_or_insert_with(|| {
            let file = match &self.storage {
                Storage::File(file, path) => Some((file.clone(), path.clone())),
                _ => None,
            };
            let previous_ms = self.context.session_duration_ms;
            SessionTiming {
                timer: SessionTimer {
                    started,
                    previous_ms,
                },
                checkpoint: Arc::new(Mutex::new(SessionTimeCheckpoint {
                    file,
                    persisted_ms: previous_ms,
                })),
            }
        });
        SessionTimeRecorder {
            timer: timing.timer,
            checkpoint: Arc::downgrade(&timing.checkpoint),
        }
    }

    pub fn session_timer(&self) -> Option<SessionTimer> {
        self.timing.as_ref().map(|timing| timing.timer)
    }

    pub fn checkpoint_session_time(&self) -> io::Result<()> {
        if let Some(timing) = &self.timing {
            drop(timing.lock_and_record()?);
        }
        Ok(())
    }
}
