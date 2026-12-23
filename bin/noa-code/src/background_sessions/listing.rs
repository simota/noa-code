use std::path::Path;
use std::{fs, io};

use serde_json::{Map, Value, json};

use super::transcripts::find_transcript_job;
use super::{Job, new_file, root};
use crate::{managed_sessions, settings, tui};

pub(super) fn jobs() -> io::Result<Vec<(Job, bool, Value)>> {
    let mut jobs = Vec::new();
    for entry in fs::read_dir(root()?)? {
        let entry = entry?;
        if let Some(id) = entry.file_name().to_str()
            && let Ok(job) = Job::open(id)
            && let Ok(active) = job.active()
            && let Ok(status) = job.status(active)
            && (active || status["kind"] != "shell" || !job.expire_shell())
        {
            jobs.push((job, active, status));
        }
    }
    jobs.sort_by_key(|(_, _, status)| std::cmp::Reverse(status["startedAt"].as_u64()));
    Ok(jobs)
}

pub(super) fn resolve(target: &str) -> io::Result<Job> {
    let target = target.to_lowercase();
    let jobs = jobs()?;
    let exact = jobs
        .iter()
        .any(|(_, _, status)| status["sessionId"] == target || status["id"] == target);
    let mut matches = jobs.into_iter().filter(|(_, _, status)| {
        status["sessionId"] == target
            || status["id"] == target
            || !exact
                && !target.is_empty()
                && status["name"]
                    .as_str()
                    .is_some_and(|name| name.to_lowercase().contains(&target))
    });
    let (job, _, _) = matches.next().ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "No matching background session.")
    })?;
    if matches.next().is_some() {
        return Err(io::Error::other(
            "Several background sessions match. Use a session ID.",
        ));
    }
    Ok(job)
}

pub(crate) fn statuses(cwd: Option<&Path>, all: bool) -> io::Result<Vec<Value>> {
    Ok(jobs()?
        .into_iter()
        .filter(|(_, active, status)| {
            (all || *active)
                && cwd.is_none_or(|cwd| {
                    status["cwd"]
                        .as_str()
                        .is_some_and(|value| Path::new(value) == cwd)
                })
        })
        .map(|(_, _, status)| status)
        .collect())
}

pub(crate) fn list(cwd: Option<&Path>, json: bool, all: bool) -> io::Result<()> {
    let cwd = cwd.map(Path::canonicalize).transpose()?;
    let jobs = statuses(cwd.as_deref(), all)?;
    if json {
        println!("{}", serde_json::to_string(&jobs)?);
    } else {
        for status in jobs {
            println!(
                "{}  {}  {}",
                status["id"].as_str().unwrap_or_default(),
                status["state"].as_str().unwrap_or_default(),
                tui::safe_text(
                    status["name"]
                        .as_str()
                        .or_else(|| status["cwd"].as_str())
                        .unwrap_or_default()
                )
            );
        }
    }
    Ok(())
}

pub(crate) fn pinned(id: &str) -> bool {
    Job::directory(id).is_ok_and(|directory| directory.join("pinned").is_file())
}

pub(crate) fn group_by_directory() -> io::Result<bool> {
    root()?.join("group-by-directory").try_exists()
}

pub(crate) fn save_grouping(by_directory: bool) -> io::Result<()> {
    let path = root()?.join("group-by-directory");
    if by_directory {
        match new_file(&path) {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error),
        }
    } else {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

fn order_file(by_directory: bool) -> &'static str {
    if by_directory {
        "order-by-directory.json"
    } else {
        "order-by-state.json"
    }
}

pub(crate) fn session_order(by_directory: bool) -> io::Result<Map<String, Value>> {
    let directory = root()?;
    settings::read_object(&directory.join(order_file(by_directory)), &directory)
}

pub(crate) fn session_position(order: &Map<String, Value>, id: &str) -> u64 {
    order.get(id).and_then(Value::as_u64).unwrap_or(u64::MAX)
}

pub(crate) fn reorder_sessions(
    by_directory: bool,
    mut members: Vec<&str>,
    selected: &str,
    neighbor: &str,
) -> io::Result<()> {
    let directory = root()?;
    settings::update_settings_file(&directory, order_file(by_directory), |order| {
        members.sort_by_key(|id| session_position(order, id));
        let position = |id| {
            members
                .iter()
                .position(|&member| member == id)
                .expect("both sessions belong to the same group")
        };
        let (from, to) = (position(selected), position(neighbor));
        members.swap(from, to);
        for (index, id) in members.into_iter().enumerate() {
            order.insert(id.to_owned(), json!(index));
        }
        order.retain(|id, _| {
            managed_sessions::parse_session_id(id).is_ok() && directory.join(id).is_dir()
        });
        Ok(())
    })
}

pub(crate) fn toggle_pin(id: &str) -> io::Result<()> {
    let job = Job::open(id)?;
    let _operation = job.operation()?;
    let path = job.directory.join("pinned");
    match new_file(&path) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => fs::remove_file(path),
        Err(error) => Err(error),
    }
}

pub(crate) fn rename(id: &str, name: &str) -> io::Result<()> {
    let name = noa_code_agent::normalize_session_name(name)?;
    let job = Job::open(id)?;
    let _operation = job.operation()?;
    Job::open(id)?.rename(&name)
}

pub(crate) fn rename_transcript(path: &Path, name: &str) -> io::Result<()> {
    let path = path.canonicalize()?;
    let name = noa_code_agent::normalize_session_name(name)?;
    if let Some(job) = find_transcript_job(&path, |job| job.active().unwrap_or(false))? {
        let _operation = job.operation()?;
        let job = Job::open(job.id())?;
        if job.transcript()?.as_deref() != Some(path.as_path()) {
            return Err(io::Error::other("The background transcript changed."));
        }
        return job.rename(&name);
    }
    noa_code_agent::SessionResume::open(&path)?.rename(&name)
}
