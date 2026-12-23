use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use noa_code_agent::SessionResume;
use serde_json::{Map, Value};

use super::listing::jobs;
use super::reply_delivery::{encode_frame, prompt_frame};
use super::transcripts::{lookup, managed_transcript, saved_session};
use super::{Job, idle, replies};
use crate::model_controls::FastModeHandoff;
use crate::plugins::archives::Archive;
use crate::{background_tasks, managed_sessions, settings, tui};

pub(crate) struct Launch<'a> {
    pub cwd: &'a Path,
    pub gateway_cwd: &'a Path,
    pub name: Option<&'a str>,
    pub id: &'a str,
    pub fork: bool,
    pub in_place: bool,
    pub same_conversation: bool,
}

pub(crate) fn launch(
    launch: Launch<'_>,
    args: Vec<OsString>,
    initial: Option<(&str, Option<&tui::QueuedDraft>)>,
) -> io::Result<String> {
    let Launch {
        cwd,
        gateway_cwd,
        name,
        id,
        fork,
        in_place,
        same_conversation,
    } = launch;
    let initial = initial.map(|(prompt, clipboard)| prompt_frame(prompt, clipboard));
    if let Some(frame) = &initial {
        encode_frame(frame)?;
    }
    let existing = lookup(id)?;
    if existing
        .as_ref()
        .map(Job::is_shell)
        .transpose()?
        .unwrap_or(false)
    {
        return Err(io::Error::other(
            "Shell jobs have no conversation to resume.",
        ));
    }
    let _operation = existing.as_ref().map(Job::operation).transpose()?;
    if existing.is_some() && !in_place {
        return Err(io::Error::other(
            "A background session already has this ID.",
        ));
    }
    if let Some(job) = lookup(id)? {
        idle::settle(&job)?;
    }
    let saved = if in_place { saved_session(id)? } else { None };
    if in_place && existing.is_none() && saved.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "No matching saved session.",
        ));
    }
    let in_use = in_place
        && (lookup(id)?
            .map(|job| job.active())
            .transpose()?
            .unwrap_or_default()
            || saved.is_some_and(|saved| saved.in_use));
    if in_use {
        let new_id = managed_sessions::random_session_id()?;
        let job = Job::create(cwd, name, &new_id)?;
        let _operation = job.operation()?;
        job.spawn(true, None, args, Some(gateway_cwd))?;
        return Ok(format!(
            "Session {id} is in use. Started a copy as {}.",
            job.short_id()
        ));
    }
    if let Some(job) = lookup(id)? {
        if same_conversation
            && !fork
            && replies::waiting(&job)?
            && let Some(path) = job.transcript()?
        {
            job.spawn_same_conversation(
                SessionResume::open(&path)?,
                args,
                None,
                Some(gateway_cwd),
                false,
            )?;
        } else {
            job.spawn(fork, None, args, Some(gateway_cwd))?;
        }
    } else {
        let job = Job::create(cwd, name, id)?;
        let _operation = job.operation()?;
        job.spawn_with_handoff(fork, None, args, None, initial.as_ref(), Some(gateway_cwd))?;
    }
    Ok(format!("Background session {}", &id[..8]))
}

pub(crate) fn launch_shell(
    cwd: &Path,
    name: Option<&str>,
    id: Option<&str>,
    script: &str,
) -> io::Result<()> {
    let id = id
        .map(str::to_owned)
        .map_or_else(managed_sessions::random_session_id, Ok)?;
    let name = name
        .map(noa_code_agent::normalize_session_name)
        .transpose()?;
    let job = Job::create_with_metadata(
        cwd,
        name.as_deref().or(Some("Shell command")),
        &id,
        None,
        "shell",
    )?;
    let _operation = job.operation()?;
    job.spawn(
        false,
        None,
        [
            OsString::from("--bg"),
            "--exec".into(),
            "--".into(),
            script.into(),
        ],
        None,
    )?;
    println!("Background shell {}", job.short_id());
    Ok(())
}

pub(crate) fn resume_saved(source: SessionResume) -> io::Result<String> {
    let path = source.path();
    let id = managed_sessions::id_from_transcript(path)
        .ok_or_else(|| io::Error::other("The saved session has no managed ID."))?;
    if jobs()?.into_iter().any(|(job, _, _)| {
        job.id() == id
            || job
                .transcript()
                .is_ok_and(|saved| saved.as_deref() == Some(path))
    }) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "This conversation already has a background session.",
        ));
    }
    let saved = source.snapshot();
    let job =
        Job::create_with_transcript(&saved.config.cwd, saved.name.as_deref(), &id, Some(path))?;
    let _operation = job.operation()?;
    job.spawn_saved(source, settings::LaunchMode::default(), None)?;
    Ok(id)
}

pub(crate) struct CarriedWork<'a> {
    pub tasks: &'a background_tasks::Handoff,
    pub prompts: &'a [crate::ide::CarriedPrompt],
    pub plugins: (&'a [PathBuf], &'a [Archive]),
    pub fast_mode: FastModeHandoff,
    pub extra_body: Option<Map<String, Value>>,
}

pub(super) enum WorkerHandoff<'a> {
    Foreground(CarriedWork<'a>),
    RestoreIdlePlugins,
}

pub(crate) fn handoff(
    cwd: &Path,
    name: Option<&str>,
    (path, identity): (&Path, &str),
    options: &[OsString],
    prompt: &str,
    work: CarriedWork<'_>,
) -> io::Result<String> {
    let path = path.canonicalize()?;
    let managed_id = managed_sessions::id_from_transcript(&path).filter(|id| {
        managed_transcript(id).is_ok_and(|transcript| transcript.as_ref() == Some(&path))
    });
    let existing = if let Some(id) = managed_id.as_deref() {
        lookup(id)?
    } else {
        jobs()?.into_iter().map(|(job, _, _)| job).find(|job| {
            job.transcript()
                .is_ok_and(|transcript| transcript.as_ref() == Some(&path))
        })
    };
    let job = match existing {
        Some(job) => job,
        None => {
            let id = managed_id.map_or_else(managed_sessions::random_session_id, Ok)?;
            Job::create_with_transcript(cwd, name, &id, Some(&path))?
        }
    };
    let _operation = job.operation()?;
    let job = Job::open(job.id())?;
    if job.active()? {
        return Err(io::Error::other(
            "This session already has a running background worker.",
        ));
    }
    let mut args = vec!["--bg".into(), "--resume".into(), path.into_os_string()];
    args.extend_from_slice(options);
    if !prompt.is_empty() {
        args.extend(["--".into(), prompt.into()]);
    }
    job.spawn_with_handoff(
        false,
        Some(identity),
        args,
        Some(WorkerHandoff::Foreground(work)),
        None,
        None,
    )?;
    Ok(job.id().to_owned())
}

pub(crate) fn copy_foreground(
    cwd: &Path,
    name: Option<&str>,
    (path, identity): (&Path, &str),
    options: &[OsString],
    prompt: &str,
) -> io::Result<String> {
    let id = managed_sessions::random_session_id()?;
    let name = match name {
        Some(name) => format!(
            "{} (fork {})",
            name.chars().take(180).collect::<String>(),
            &id[..8]
        ),
        None => format!("Fork {}", &id[..8]),
    };
    let job = Job::create(cwd, Some(&name), &id)?;
    let _operation = job.operation()?;
    let path = path.canonicalize()?;
    let mut args = vec![
        "--bg".into(),
        "--resume".into(),
        path.into_os_string(),
        "--name".into(),
        name.into(),
    ];
    args.extend_from_slice(options);
    if !prompt.is_empty() {
        args.extend(["--".into(), prompt.into()]);
    }
    job.spawn(true, Some(identity), args, None)?;
    Ok(id)
}
