use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use noa_code_core::file_lock::{FileLock, LockError, held_exclusively};
use serde_json::json;

use super::{Job, create_marker, managed_sessions, plugins, wait_for_stop};

pub(crate) const RETIRE_WORKER: &str = "retire_idle_worker";
const RETIRED: &str = "idle-retired";
const IDLE_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const CHECK_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Observation {
    activity: SystemTime,
    attachment: Option<SystemTime>,
    input_length: u64,
}

#[derive(Default)]
pub(super) struct Monitor {
    since: Option<(Instant, Observation)>,
    next_check: Option<Instant>,
    reported_error: bool,
}

impl Monitor {
    pub(super) fn poll(&mut self, job: &Job, now: Instant, log: &mut impl Write) -> io::Result<()> {
        if self.next_check.is_some_and(|next| now < next) {
            return Ok(());
        }
        self.next_check = Some(now + CHECK_INTERVAL);
        match self.check(job, now) {
            Ok(()) => self.reported_error = false,
            Err(error) => {
                self.since = None;
                if !self.reported_error {
                    writeln!(log, "Cannot check background worker idleness: {error}")?;
                    self.reported_error = true;
                }
            }
        }
        Ok(())
    }

    fn check(&mut self, job: &Job, now: Instant) -> io::Result<()> {
        let observation = unattended(job)?;
        if self.due(now, observation)
            && let Some(_operation) = try_operation(job)?
        {
            if unattended(job)? == observation {
                job.send(&probe(&managed_sessions::random_session_id()?))?;
            }
            self.since = None;
        }
        Ok(())
    }

    fn due(&mut self, now: Instant, observation: Option<Observation>) -> bool {
        let Some(observation) = observation else {
            self.since = None;
            return false;
        };
        if let Some((since, previous)) = self.since
            && previous == observation
        {
            return now.duration_since(since) >= IDLE_TIMEOUT;
        }
        self.since = Some((now, observation));
        false
    }
}

fn unattended(job: &Job) -> io::Result<Option<Observation>> {
    if job.directory.join("pinned").try_exists()?
        || job.path("stop").try_exists()?
        || job.path(RETIRED).try_exists()?
    {
        return Ok(None);
    }
    let activity = match fs::read_to_string(job.path("activity")) {
        Ok(activity) if activity == "idle" => fs::metadata(job.path("activity"))?.modified()?,
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let attachment = match OpenOptions::new()
        .read(true)
        .write(true)
        .open(job.path("attachment"))
    {
        Ok(file) if held_exclusively(&file)? => return Ok(None),
        Ok(file) => Some(file.metadata()?.modified()?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    Ok(Some(Observation {
        activity,
        attachment,
        input_length: fs::metadata(job.input_path())?.len(),
    }))
}

fn try_lock(file: File) -> io::Result<Option<FileLock>> {
    match FileLock::try_exclusive(file) {
        Ok(lock) => Ok(Some(lock)),
        Err(LockError::Held(_)) => Ok(None),
        Err(LockError::Failed(error)) => Err(error),
    }
}

fn try_operation(job: &Job) -> io::Result<Option<FileLock>> {
    let Some(operation) = try_lock(File::open(&job.directory)?)? else {
        return Ok(None);
    };
    job.check_operation(&operation)?;
    Ok((Job::open(job.id())?.run == job.run).then_some(operation))
}

fn probe(id: &str) -> serde_json::Value {
    json!({"type":"control_request","request_id":id,"request":{"subtype":RETIRE_WORKER}})
}

fn job_from_input(input: &Path) -> Job {
    let run = input.parent().expect("background run directory");
    Job {
        directory: run.parent().expect("background job directory").to_owned(),
        run: run.to_owned(),
    }
}

pub(crate) fn clear_plugin_snapshot(input: &Path) -> io::Result<()> {
    job_from_input(input).clear_idle_plugin_dirs()
}

pub(crate) fn accept(input: &Path, id: &str, plugins: &[plugins::Directory]) -> io::Result<bool> {
    let job = job_from_input(input);
    let Some(_operation) = try_operation(&job)? else {
        return Ok(false);
    };
    if unattended(&job)?.is_none()
        || job.pending_approval()?.is_some()
        || job.transcript()?.is_none()
    {
        return Ok(false);
    }
    let input = OpenOptions::new().read(true).write(true).open(input)?;
    let Some(mut input) = try_lock(input)? else {
        return Ok(false);
    };
    let mut expected = serde_json::to_vec(&probe(id))?;
    expected.push(b'\n');
    if input.metadata()?.len() < expected.len() as u64 {
        return Ok(false);
    }
    input.seek(SeekFrom::End(-(expected.len() as i64)))?;
    let mut tail = vec![0; expected.len()];
    input.read_exact(&mut tail)?;
    if tail != expected {
        return Ok(false);
    }
    let saved = job.save_idle_plugin_dirs(plugins)?;
    let result = create_marker(&job.path(RETIRED));
    if result.is_err() && saved {
        job.clear_idle_plugin_dirs()?;
    }
    result.map(|()| true)
}

pub(super) fn settle(job: &Job) -> io::Result<()> {
    if retired(job)? {
        wait_for_stop(job, Duration::from_secs(10))?;
    }
    Ok(())
}

pub(super) fn retired(job: &Job) -> io::Result<bool> {
    job.path(RETIRED).try_exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_must_remain_unattached_and_idle_for_an_hour() {
        let now = Instant::now();
        let initial = Observation {
            activity: SystemTime::UNIX_EPOCH,
            attachment: None,
            input_length: 0,
        };
        let mut idle = Monitor::default();
        assert!(!idle.due(now, Some(initial)));
        assert!(!idle.due(now + IDLE_TIMEOUT - CHECK_INTERVAL, Some(initial)));
        assert!(idle.due(now + IDLE_TIMEOUT, Some(initial)));
        assert!(!idle.due(now + IDLE_TIMEOUT, None));
        assert!(!idle.due(now + IDLE_TIMEOUT * 2, Some(initial)));
        let changed = Observation {
            input_length: 100,
            ..initial
        };
        assert!(!idle.due(now + IDLE_TIMEOUT * 3, Some(changed)));
        assert!(idle.due(now + IDLE_TIMEOUT * 4, Some(changed)));
    }
}
