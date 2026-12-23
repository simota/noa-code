use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use super::super::links::{PullRequestFilter, Request};
use super::status::Status;
use super::{FILE, Requests};
use crate::settings;

pub(super) fn save_requests(job: &Path, updates: Requests) -> io::Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let path = job.join(FILE);
    let mut record = settings::read_object(&path, job)?;
    let mut saved = saved_requests(&record);
    let mut changed = false;
    for (request, status) in updates {
        if !saved.contains_key(&request)
            || status != Status::Unknown && saved.get(&request) != Some(&status)
        {
            saved.insert(request, status);
            changed = true;
        }
    }
    if changed {
        record.insert(
            "urls".into(),
            json!(saved.keys().map(Request::url).collect::<Vec<_>>()),
        );
        let statuses = saved
            .into_iter()
            .filter_map(|(request, status)| {
                (status != Status::Unknown).then(|| (request.url(), json!(status.key())))
            })
            .collect::<serde_json::Map<_, _>>();
        record.insert("statuses".into(), Value::Object(statuses));
        settings::replace_object(&path, &record)?;
    }
    Ok(())
}

pub(super) fn saved_urls(record: &serde_json::Map<String, Value>) -> impl Iterator<Item = &str> {
    record
        .get("urls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

pub(super) fn saved_requests(record: &serde_json::Map<String, Value>) -> Requests {
    let mut requests = saved_urls(record)
        .filter_map(Request::parse)
        .map(|request| (request, Status::Unknown))
        .collect::<Requests>();
    if let Some(statuses) = record.get("statuses").and_then(Value::as_object) {
        for (url, status) in statuses {
            if let Some(request) = Request::parse(url)
                && let Some(status) = status.as_str().and_then(Status::parse)
            {
                requests.insert(request, status);
            }
        }
    }
    requests
}

pub(in crate::background_sessions) fn path(job: &Path) -> PathBuf {
    job.join(FILE)
}

pub(in crate::background_sessions) fn linked_to(
    job: &Path,
    filter: &PullRequestFilter,
) -> io::Result<bool> {
    let record = settings::read_object(&path(job), job)?;
    Ok(saved_urls(&record).any(|url| filter.matches_url(url)))
}

pub(in crate::background_sessions) fn read(path: &Path) -> io::Result<Option<Arc<Requests>>> {
    let job = path.parent().expect("pull request file directory");
    let record = settings::read_object(path, job)?;
    Ok(Some(Arc::new(saved_requests(&record))))
}
