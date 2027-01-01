use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::{fs, io};

use noa_code_agent::{SavedSession, Session};

use super::{CARRIED_SCHEDULES, Job, jobs_directory};
use crate::{managed_sessions, settings};

pub(crate) fn saved_session(id: &str) -> io::Result<Option<SavedSession>> {
    session_transcript(id)?
        .map(|path| Session::read(&path))
        .transpose()
}

pub(crate) fn session_transcript(id: &str) -> io::Result<Option<PathBuf>> {
    match lookup(id)? {
        Some(job) => job.transcript(),
        None => managed_transcript(id),
    }
}

pub(super) fn managed_transcript(id: &str) -> io::Result<Option<PathBuf>> {
    managed_transcript_from(&managed_sessions::Store::from_environment()?, id)
}

pub(super) fn managed_transcript_from(
    store: &managed_sessions::Store,
    id: &str,
) -> io::Result<Option<PathBuf>> {
    match store.resolve(id) {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) enum BackgroundTranscriptState {
    Finished,
    Unfinished,
    RunningHandoff(String),
}

pub(crate) fn conversation_transcripts(
    state_directory: &Path,
) -> io::Result<HashMap<PathBuf, BackgroundTranscriptState>> {
    let mut transcripts = HashMap::new();
    let Some(directory) = settings::private_directory(&jobs_directory(state_directory))? else {
        return Ok(transcripts);
    };
    for entry in fs::read_dir(&directory)? {
        let name = entry?.file_name();
        let Some(job) = name
            .to_str()
            .and_then(|id| Job::directory_in(&directory, id).ok())
            .and_then(|path| Job::open_directory(path).ok())
        else {
            continue;
        };
        let Some(path) = job.transcript().ok().flatten() else {
            continue;
        };
        let state = match job.active() {
            Ok(true) if job.path(CARRIED_SCHEDULES).is_file() => {
                BackgroundTranscriptState::RunningHandoff(job.id().to_owned())
            }
            Ok(false)
                if job
                    .exit_state()
                    .is_some_and(|exit| matches!(exit.trim(), "done" | "stopped" | "failed")) =>
            {
                BackgroundTranscriptState::Finished
            }
            _ => BackgroundTranscriptState::Unfinished,
        };
        let current = transcripts
            .entry(path)
            .or_insert(BackgroundTranscriptState::Finished);
        if matches!(state, BackgroundTranscriptState::RunningHandoff(_))
            || matches!(current, BackgroundTranscriptState::Finished)
        {
            *current = state;
        }
    }
    Ok(transcripts)
}

pub(crate) fn conversation_transcript(state: &Path, id: &str) -> io::Result<Option<PathBuf>> {
    let Some(directory) = settings::private_directory(&jobs_directory(state))? else {
        return Ok(None);
    };
    match Job::directory_in(&directory, id).and_then(Job::open_directory) {
        Ok(job) => job.transcript(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn open_conversation(path: &Path) -> io::Result<noa_code_agent::SessionResume> {
    noa_code_agent::SessionResume::open(path).map_err(|error| {
        if error.kind() == io::ErrorKind::WouldBlock {
            io::Error::other("This conversation is already open.")
        } else {
            error
        }
    })
}

pub(super) fn lookup(id: &str) -> io::Result<Option<Job>> {
    match Job::open(id) {
        Ok(job) => Ok(Some(job)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn job_for_transcript(transcript: &Path) -> io::Result<Option<Job>> {
    find_transcript_job(&transcript.canonicalize()?, |_| true)
}

pub(crate) fn running_conversation(transcript: &Path) -> io::Result<Option<Job>> {
    match transcript.canonicalize() {
        Ok(path) => find_transcript_job(&path, |job| job.active().unwrap_or(false)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn find_transcript_job(
    transcript: &Path,
    matches_run: impl Fn(&Job) -> bool,
) -> io::Result<Option<Job>> {
    let Some(directory) =
        settings::private_directory(&jobs_directory(&managed_sessions::state_directory()?))?
    else {
        return Ok(None);
    };
    let open = |id: &str| Job::directory_in(&directory, id).and_then(Job::open_directory);
    let matches = |job: &Job| {
        job.transcript()
            .is_ok_and(|path| path.as_deref() == Some(transcript))
            && matches_run(job)
    };
    if let Some(id) = managed_sessions::id_from_transcript(transcript)
        && let Ok(job) = open(&id)
        && matches(&job)
    {
        return Ok(Some(job));
    }
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        if let Some(id) = entry.file_name().to_str()
            && let Ok(job) = open(id)
            && matches(&job)
        {
            return Ok(Some(job));
        }
    }
    Ok(None)
}
