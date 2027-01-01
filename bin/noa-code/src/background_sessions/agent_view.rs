use std::path::{Path, PathBuf};
use std::{fs, io};

use serde_json::{Value, json};

use super::listing::jobs;
use super::transcripts::lookup;
use super::{AgentViewResult, Job, jobs_directory, links, pull_requests};
use crate::{managed_sessions, settings};

pub(crate) fn record_agent_view_result(
    input: &Path,
    failed: bool,
    scheduled: bool,
    missing_gateway: bool,
) -> io::Result<()> {
    let directory = input.parent().expect("background run directory");
    let id = managed_sessions::random_session_id()?;
    let record = json!({
        "id":id,
        "failed":failed,
        "scheduled":scheduled,
        "missingGateway":missing_gateway,
    });
    settings::replace_object(
        &directory.join("last-result.json"),
        record.as_object().expect("background result"),
    )
}

pub(crate) struct AgentViewActivity {
    pub(crate) run: PathBuf,
    pub(crate) approval: Option<String>,
    pub(crate) result: Option<AgentViewResult>,
    pub(crate) requests: pull_requests::Requests,
}

impl AgentViewActivity {
    pub(crate) fn needs_review(&self) -> bool {
        self.requests
            .values()
            .any(|status| status.requires_review())
    }
}

pub(crate) fn agent_view_rows() -> io::Result<Vec<(Value, Option<AgentViewActivity>)>> {
    Ok(jobs()?
        .into_iter()
        .map(|(job, _, status)| {
            let activity = (status["kind"] == "background").then(|| AgentViewActivity {
                approval: (status["state"] == "blocked")
                    .then(|| job.pending_approval().ok().flatten().map(|(id, _)| id))
                    .flatten(),
                result: job.last_result(),
                requests: job.visible_requests(),
                run: job.run,
            });
            (status, activity)
        })
        .collect())
}

pub(crate) fn agent_view_hook_context(id: &str) -> Option<(PathBuf, Option<PathBuf>)> {
    let job = lookup(id).ok()??;
    Some((job.recorded_cwd().ok()?, job.transcript().ok().flatten()))
}

pub(crate) fn first_prompt_contains(id: &str, query: &str) -> bool {
    let Ok(job) = Job::open(id) else {
        return false;
    };
    let transcript = job.search_transcript();
    job.first_prompt(transcript.as_deref())
        .is_some_and(|prompt| prompt.lowercase.contains(query))
}

pub(crate) fn link_matches(id: &str, query: &links::Query) -> bool {
    let Ok(job) = Job::open(id) else {
        return false;
    };
    let transcript = job.search_transcript();
    let prompt = job.first_prompt(transcript.as_deref());
    let discovered = (!matches!(query, links::Query::Url(_)))
        .then(|| job.linked_requests())
        .flatten();
    query.matches(
        prompt.as_deref(),
        transcript.as_deref(),
        discovered.iter().flat_map(|requests| requests.keys()),
    )
}

pub(crate) struct PullRequestSession {
    pub(crate) linked: bool,
    pub(crate) active: Option<String>,
}

pub(crate) fn pull_request_sessions(
    filter: &links::PullRequestFilter,
) -> io::Result<std::collections::BTreeMap<PathBuf, PullRequestSession>> {
    let directory = jobs_directory(&managed_sessions::state_directory()?);
    let mut sessions = std::collections::BTreeMap::new();
    let jobs = match fs::read_dir(directory) {
        Ok(jobs) => jobs,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(sessions),
        Err(error) => return Err(error),
    };
    for entry in jobs {
        let name = entry?.file_name();
        let Some(job) = name.to_str().and_then(|id| Job::open(id).ok()) else {
            continue;
        };
        if !job.is_shell().is_ok_and(|shell| !shell) {
            continue;
        }
        let Some(path) = job
            .transcript()
            .ok()
            .flatten()
            .and_then(|path| path.canonicalize().ok())
        else {
            continue;
        };
        let linked = pull_requests::linked_to(&job.directory, filter).unwrap_or(false);
        let session = sessions.entry(path).or_insert(PullRequestSession {
            linked: false,
            active: None,
        });
        session.linked |= linked;
        if job.active().is_ok_and(|active| active) {
            session.active = Some(job.id().to_owned());
        }
    }
    Ok(sessions)
}

pub(crate) fn main_agent_matches(id: &str, query: &str) -> bool {
    Job::open(id)
        .and_then(|job| job.main_agent())
        .ok()
        .flatten()
        .is_some_and(|name| query.is_empty() || name.to_lowercase() == query)
}
