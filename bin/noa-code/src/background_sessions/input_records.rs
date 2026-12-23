use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use std::{fs, io};

use noa_code_core::file_lock::held_exclusively;
use serde_json::{Map, Value, json};

use super::transcripts::lookup;
use super::{ACTIVE_SUBAGENTS, MAIN_AGENT, PEER_REVIEW_DISPLAYED, POLL, new_file};
use crate::{managed_sessions, settings};

pub(crate) struct PendingApproval(PathBuf);

impl PendingApproval {
    pub(crate) fn publish(directory: &Path, id: &str, request: &Value) -> io::Result<Self> {
        let temporary = Self(directory.join(format!("pending-{id}")));
        let path = directory.join(format!("approval-{id}"));
        serde_json::to_writer(new_file(&temporary.0)?, request)?;
        fs::rename(&temporary.0, &path)?;
        Ok(Self(path))
    }
}

impl Drop for PendingApproval {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(crate) fn save_cwd(input: Option<&Path>, cwd: &Path) -> io::Result<()> {
    if let Some(run) = input.and_then(Path::parent)
        && let Some(job) = run.parent()
    {
        let pending = run.join("working-directory.json");
        serde_json::to_writer(new_file(&pending)?, cwd)?;
        fs::rename(pending, job.join("working-directory.json"))?;
    }
    Ok(())
}

pub(super) fn write_name(directory: &Path, name: &str) -> io::Result<()> {
    let id = managed_sessions::random_session_id()?;
    let pending = directory.join(format!("pending-name-{id}"));
    let file = new_file(&pending)?;
    let result = serde_json::to_writer(file, name)
        .map_err(io::Error::from)
        .and_then(|()| fs::rename(&pending, directory.join("name.json")));
    if result.is_err() {
        let _ = fs::remove_file(pending);
    }
    result
}

pub(crate) fn save_provisional_name(input: &Path, name: &str) -> io::Result<()> {
    let directory = input
        .parent()
        .and_then(Path::parent)
        .expect("background job directory");
    write_name(directory, name)
}

pub(crate) fn save_checkout(input: &Path, root: &Path) -> io::Result<()> {
    let job = input
        .parent()
        .and_then(Path::parent)
        .expect("background run directory");
    let id = job
        .file_name()
        .and_then(|name| name.to_str())
        .expect("background session UUID");
    if let Some(checkout) =
        crate::worktree::RecordedCheckout::background(root, &format!("background-{id}"))?
    {
        serde_json::to_writer(new_file(&job.join("checkout.json"))?, &checkout.encode()?)?;
    }
    Ok(())
}

pub(crate) fn origin(id: &str) -> io::Result<Option<PathBuf>> {
    lookup(id)?.map(|job| job.cwd()).transpose()
}

pub(crate) struct Input {
    reader: File,
    path: PathBuf,
}

impl Input {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        Ok(Self {
            reader: File::open(path)?,
            path: path.to_owned(),
        })
    }
}

impl Read for Input {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            let count = self.reader.read(buffer)?;
            if count != 0 || !self.path.is_file() {
                return Ok(count);
            }
            std::thread::sleep(POLL);
        }
    }
}

pub(crate) fn activity(input: Option<&Path>, status: &str) -> io::Result<()> {
    if let Some(directory) = input.and_then(Path::parent) {
        fs::write(directory.join("activity"), status)?;
    }
    Ok(())
}

pub(crate) fn has_attachment(input: &Path) -> io::Result<bool> {
    Ok(attachment_started(input)?.is_some())
}

pub(crate) fn attachment_started(input: &Path) -> io::Result<Option<SystemTime>> {
    let run = input.parent().expect("background run directory");
    let lease = match File::open(run.join("attachment")) {
        Ok(lease) => lease,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if held_exclusively(&lease)? {
        lease.metadata()?.modified().map(Some)
    } else {
        Ok(None)
    }
}

pub(crate) async fn wait_for_peer_review_display(input: &Path, display_id: &str) -> io::Result<()> {
    let run = input.parent().expect("background run directory");
    let path = run.join(PEER_REVIEW_DISPLAYED);
    while settings::read_personal_file(&path, run)?.as_deref() != Some(display_id.as_bytes()) {
        tokio::time::sleep(POLL).await;
    }
    Ok(())
}

pub(crate) async fn wait_for_goal_attachment(ready: Option<(&Path, Instant)>) -> io::Result<()> {
    let Some((input, deadline)) = ready else {
        return std::future::pending().await;
    };
    tokio::time::sleep_until(deadline.into()).await;
    while !has_attachment(input)? {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Ok(())
}

pub(crate) fn record_main_agent(input: Option<&Path>, name: Option<&str>) -> io::Result<()> {
    if let Some(run) = input.and_then(Path::parent) {
        let record = Map::from_iter([("name".into(), json!(name))]);
        settings::replace_object(&run.join(MAIN_AGENT), &record)?;
    }
    Ok(())
}

pub(crate) fn record_subagent_activity(run: &Path, active: bool) -> io::Result<()> {
    let path = run.join(ACTIVE_SUBAGENTS);
    let (result, unchanged) = if active {
        (new_file(&path).map(drop), io::ErrorKind::AlreadyExists)
    } else {
        (fs::remove_file(&path), io::ErrorKind::NotFound)
    };
    match result {
        Err(error) if error.kind() == unchanged => Ok(()),
        result => result,
    }
}
