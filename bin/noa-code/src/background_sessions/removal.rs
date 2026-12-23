use std::collections::HashMap;
use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Instant;
use std::{fs, io};

use noa_code_agent::Session;
use noa_code_core::file_lock::{FileLock, LockError, held};
use serde_json::Value;

use super::child_tasks::{ChildTask, lock_child_tasks};
use super::listing::resolve;
use super::workers::{request_worker_exit, stop_run, wait_for_stop};
use super::{FORCE_STOP_TIMEOUT, Job, POLL, open_private_job_file};
use crate::managed_sessions;
use crate::shutdown::BackgroundWorker;

pub(crate) fn remove(target: &str) -> io::Result<String> {
    let job = resolve(target)?;
    let _operation = job.operation()?;
    let job = Job::open(job.id())?;
    remove_stopped(&job)?;
    Ok(format!("Removed background session {}", job.short_id()))
}

pub(crate) struct RemovalTarget {
    job: Job,
    identity: (u64, u64),
    unresponsive: Option<io::Result<WorkerTermination>>,
}

enum WorkerTermination {
    Direct(BackgroundWorker),
    Supervised(File),
}

fn holds_supervisor_lease(job: &Job, lease: &File) -> io::Result<bool> {
    let opened = lease.metadata()?;
    let current = job.path("supervisor").symlink_metadata()?;
    if (opened.dev(), opened.ino()) != (current.dev(), current.ino()) {
        return Ok(false);
    }
    held(lease)
}

impl WorkerTermination {
    fn terminate(&self, job: &Job) -> io::Result<()> {
        match self {
            Self::Direct(worker) => worker.terminate(),
            Self::Supervised(lease) => {
                if !holds_supervisor_lease(job, lease)? {
                    return Err(io::Error::other(
                        "The background supervisor changed after confirmation opened.",
                    ));
                }
                request_worker_exit(&job.path("force-stop"))?;
                let deadline = Instant::now() + FORCE_STOP_TIMEOUT;
                while holds_supervisor_lease(job, lease)? {
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "The background supervisor has not reaped its worker.",
                        ));
                    }
                    std::thread::sleep(POLL);
                }
                Ok(())
            }
        }
    }
}

impl RemovalTarget {
    pub(crate) fn prepare(status: &Value) -> io::Result<Self> {
        let id = status["sessionId"]
            .as_str()
            .ok_or_else(|| io::Error::other("The background session has no ID."))?;
        let job = Job::open(id)?;
        let directory = job.directory.symlink_metadata()?;
        let metadata = job.metadata()?;
        if metadata["startedAt"] != status["startedAt"] || metadata["cwd"] != status["cwd"] {
            return Err(io::Error::other(
                "The listed background session was replaced.",
            ));
        }
        Ok(Self {
            job,
            identity: (directory.dev(), directory.ino()),
            unresponsive: None,
        })
    }

    pub(crate) fn id(&self) -> &str {
        self.job.id()
    }

    pub(crate) fn short_id(&self) -> &str {
        self.job.short_id()
    }

    fn lock(&self) -> io::Result<FileLock> {
        let job = &self.job;
        let operation = File::open(&job.directory)?;
        let operation = FileLock::try_exclusive(operation).map_err(|error| match error {
            LockError::Held(_) => {
                io::Error::other("Another operation is using the background session.")
            }
            LockError::Failed(error) => error,
        })?;
        if job.check_operation(&operation)? != self.identity || Job::open(job.id())?.run != job.run
        {
            return Err(io::Error::other(
                "The background session changed after confirmation opened.",
            ));
        }
        Ok(operation)
    }

    pub(crate) fn stop(&mut self) -> io::Result<()> {
        let _operation = self.lock()?;
        let result = stop_run(&self.job);
        if result.is_err() && self.job.path("stop").is_file() {
            self.unresponsive = Some(self.identify_termination());
        }
        result
    }

    fn identify_termination(&self) -> io::Result<WorkerTermination> {
        let error = match self.identify_worker() {
            Ok(worker) => return Ok(WorkerTermination::Direct(worker)),
            Err(error) => error,
        };
        match File::open(self.job.path("supervisor")) {
            Ok(lease) if holds_supervisor_lease(&self.job, &lease)? => {
                Ok(WorkerTermination::Supervised(lease))
            }
            Ok(_) => Err(error),
            Err(missing) if missing.kind() == io::ErrorKind::NotFound => Err(error),
            Err(error) => Err(error),
        }
    }

    fn identify_worker(&self) -> io::Result<BackgroundWorker> {
        let pid = fs::read_to_string(self.job.path("worker"))?
            .trim()
            .parse()
            .map_err(io::Error::other)?;
        let generation = self
            .job
            .run
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("run-"))
            .ok_or_else(|| io::Error::other("The background worker has no identified run."))?;
        BackgroundWorker::identify(pid, self.id(), generation, &self.job.path("lock"))
    }

    pub(crate) fn remove(&self) -> io::Result<()> {
        let _operation = self.lock()?;
        let job = &self.job;
        if job.active()? {
            let cwd = job.effective_cwd()?;
            removable_worktree(job, &cwd)?;
            match &self.unresponsive {
                Some(Ok(worker)) => {
                    worker.terminate(job)?;
                    wait_for_stop(job, FORCE_STOP_TIMEOUT)?;
                }
                Some(Err(error)) if error.kind() != io::ErrorKind::Unsupported => {
                    return Err(io::Error::other(format!(
                        "Cannot verify the background worker: {error}"
                    )));
                }
                _ => stop_run(job)?,
            }
        }
        remove_stopped(job)
    }
}

fn removable_worktree(
    job: &Job,
    cwd: &Path,
) -> io::Result<Option<(crate::worktree::RecordedCheckout, PathBuf)>> {
    let checkout = match fs::read(job.directory.join("checkout.json")) {
        Ok(bytes) => Some(crate::worktree::RecordedCheckout::decode(
            &serde_json::from_slice(&bytes)?,
        )?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let destination = job.cwd()?;
    if let Some(checkout) = checkout {
        checkout.check_background_removal(job.id())?;
        if !destination.is_dir()
            || destination.canonicalize()? != destination
            || destination.starts_with(&checkout.root)
        {
            return Err(io::Error::other(
                "The original working directory is not available.",
            ));
        }
        return Ok(Some((checkout, destination)));
    }
    if cwd != destination && crate::worktree::location(cwd).is_some() {
        return Err(io::Error::other(
            "The worktree is not recorded as owned by this background session.",
        ));
    }
    Ok(None)
}

fn remove_stopped(job: &Job) -> io::Result<()> {
    let _leases = lock_stopped_children(job)?;
    let cwd = job.effective_cwd()?;
    if let Some((checkout, destination)) = removable_worktree(job, &cwd)? {
        let mut session = job
            .transcript()?
            .map(|path| Session::open(&path))
            .transpose()?;
        let mut journal = if cwd.starts_with(&checkout.root) {
            session.take().map(|session| {
                let system = session.config.system.clone();
                (session.into_journal(), system)
            })
        } else {
            None
        };
        if let Some((journal, system)) = &mut journal {
            journal.change_directory(&destination, system)?;
        }
        if let Err(error) = checkout.remove_background(job.id()) {
            if let Some((journal, system)) = &mut journal {
                journal.change_directory(&cwd, system)?;
            }
            return Err(error);
        }
    }
    fs::remove_dir_all(&job.directory)
}

pub(crate) fn purge_workspace(id: &str) -> io::Result<PathBuf> {
    let directory = Job::directory(id)?;
    let record: Value = serde_json::from_reader(open_private_job_file(
        &directory.join("job.json"),
        &directory,
    )?)?;
    record["cwd"]
        .as_str()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && record["sessionId"] == id)
        .ok_or_else(|| io::Error::other("Invalid background session identity."))
}

pub(crate) fn lock_purge_data(id: &str, path: &Path) -> io::Result<Vec<FileLock>> {
    let job = Job::open(id)?;
    if job.directory != path {
        return Err(io::Error::other(
            "The background session directory changed.",
        ));
    }
    let operation = job.operation()?;
    let job = Job::open(id)?;
    job.check_operation(&operation)?;
    let mut locks = lock_stopped_children(&job)?;
    locks.push(operation);
    Ok(locks)
}

fn lock_stopped_children(job: &Job) -> io::Result<Vec<FileLock>> {
    if job.active()? {
        return Err(io::Error::other(
            "Stop the background session before removing it.",
        ));
    }
    let deadline = Instant::now() + FORCE_STOP_TIMEOUT;
    let mut child_leases = HashMap::new();
    for entry in fs::read_dir(&job.directory)? {
        let name = entry?.file_name();
        if let Some(generation) = name.to_str().and_then(|name| name.strip_prefix("run-"))
            && managed_sessions::parse_session_id(generation).is_ok()
        {
            let run = Job::run_directory(&job.directory, generation)?;
            for kind in [ChildTask::Bash, ChildTask::Pane] {
                lock_child_tasks(&run, kind, deadline, &mut child_leases)?;
            }
        }
    }
    Ok(child_leases.into_values().collect())
}
