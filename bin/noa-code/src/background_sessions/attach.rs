use std::collections::{HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io;
use std::io::{BufRead, BufReader, IsTerminal};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use noa_code_core::file_lock::FileLock;
use noa_code_tools::AskUserQuestion;
use serde_json::{Value, json};

use super::attachment::Attachment;
use super::listing::resolve;
use super::transcripts::running_conversation;
use super::{Job, idle, shell_job};
use crate::{settings, tui};

#[derive(PartialEq, Eq)]
pub(crate) struct RestartConfirmation {
    run: PathBuf,
    identity: (u64, u64),
}

pub(crate) enum AttachOutcome {
    Detached(Option<String>),
    ConfirmRestart(RestartConfirmation),
}

pub(crate) struct PreparedAttachment {
    job: Job,
    attachment: FileLock,
}

impl PreparedAttachment {
    pub(crate) fn prepare(target: &Job) -> io::Result<Option<Self>> {
        let _operation = target.operation()?;
        let job = Job::open(target.id())?;
        idle::settle(&job)?;
        if job.run != target.run || !job.active()? {
            return Ok(None);
        }
        let attachment = lock_attachment(&job)?;
        Ok(Some(Self { job, attachment }))
    }

    pub(crate) fn open(
        self,
        verbose: bool,
        load_settings: impl FnOnce(&Path) -> Result<settings::Settings, String>,
    ) -> io::Result<AttachOutcome> {
        let settings = load_settings(&self.job.recorded_cwd()?).map_err(io::Error::other)?;
        let id = self.job.id();
        let title = self.job.display_name(&self.job.metadata()?)?;
        eprintln!(
            "Opening \"{}\", running in the background ({id})",
            tui::safe_text(title.as_deref().unwrap_or(id))
        );
        attach_conversation(self.job, self.attachment, verbose, None, &settings)
    }
}

pub(crate) fn attach(
    target: &str,
    mode: settings::LaunchMode,
    trusted_directory: Option<&Path>,
    restart: Option<&RestartConfirmation>,
    verbose: bool,
    load_settings: impl FnOnce(&Path) -> Result<settings::Settings, String>,
) -> io::Result<AttachOutcome> {
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Err(io::Error::other(
            "Attaching requires an interactive terminal.",
        ));
    }
    let job = resolve(target)?;
    let operation = job.operation()?;
    let job = Job::open(job.id())?;
    let shell = job.is_shell()?;
    idle::settle(&job)?;
    let (job, history) = if !shell && !job.active()? {
        if let Some(path) = job.transcript()? {
            let (job, history) = job.wake(&path, mode, trusted_directory)?;
            (job, Some(history))
        } else {
            job.check_fresh_restart()?;
            let needed = RestartConfirmation {
                run: job.run.clone(),
                identity: job.check_operation(&operation)?,
            };
            if restart != Some(&needed) {
                return Ok(AttachOutcome::ConfirmRestart(needed));
            }
            (job.restart_fresh(mode, trusted_directory)?, None)
        }
    } else {
        (job, None)
    };
    let attachment = lock_attachment(&job)?;
    drop(operation);
    if shell {
        return shell_job::attach(&job).map(|()| AttachOutcome::Detached(None));
    }
    let settings = load_settings(&job.recorded_cwd()?).unwrap_or_else(|error| {
        eprintln!("Cannot load the session's settings; using defaults: {error}");
        settings::Settings::default()
    });
    attach_conversation(job, attachment, verbose, history, &settings)
}

pub(crate) fn attach_running_conversation(
    transcript: &Path,
    prompt: Option<&str>,
    restriction: Option<&str>,
    verbose: bool,
    load_settings: impl FnOnce(&Path) -> Result<settings::Settings, String>,
) -> io::Result<Option<AttachOutcome>> {
    let Some(target) = running_conversation(transcript)? else {
        return Ok(None);
    };
    let operation = target.operation()?;
    let job = Job::open(target.id())?;
    idle::settle(&job)?;
    if job.run != target.run || !job.active()? {
        return Ok(None);
    }
    let refused = |reason: &str| {
        let id = job.id();
        io::Error::other(format!(
            "Session {id} is running in the background. {reason} Run `noa-code attach {id}` to open it."
        ))
    };
    if let Some(reason) = restriction {
        return Err(refused(reason));
    }
    let settings = load_settings(&job.recorded_cwd()?).map_err(io::Error::other)?;
    if !settings.agent_view_enabled() {
        return Err(refused("Agent view is disabled."));
    }
    let mut prompt = prompt.unwrap_or_default().to_owned();
    let cleanup = tui::prompt_cleanup::clean(&mut prompt, true);
    if prompt.trim_start().starts_with(['/', '!']) {
        return Err(refused(
            "Your prompt was not sent to it because it starts with a slash or shell command.",
        ));
    }
    let prompt = (!prompt.trim().is_empty()).then_some(prompt.as_str());
    if prompt.is_some()
        && job
            .pending_approval()?
            .is_some_and(|(_, request)| request["tool_name"] == AskUserQuestion::NAME)
    {
        return Err(refused(
            "Your prompt was not sent to it because the session is waiting for your answer to a question.",
        ));
    }
    let attachment = lock_attachment(&job)?;
    if let Some(notice) = cleanup.notice() {
        eprintln!("{notice}");
    }
    if let Some(prompt) = prompt {
        job.send_prompt(prompt)?;
        eprintln!(
            "Sent your prompt to the background session ({}); opening it…",
            job.id()
        );
    }
    drop(operation);
    attach_conversation(job, attachment, verbose, None, &settings).map(Some)
}

fn lock_attachment(job: &Job) -> io::Result<FileLock> {
    let attachment = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(job.path("attachment"))?;
    let attachment = FileLock::try_exclusive(attachment)?;
    attachment.set_modified(SystemTime::now())?;
    Ok(attachment)
}

fn attach_conversation(
    job: Job,
    attachment: FileLock,
    verbose: bool,
    history: Option<tui::transcript::Transcript>,
    settings: &settings::Settings,
) -> io::Result<AttachOutcome> {
    let id = job.id().to_owned();
    let name = job.display_name(&job.metadata()?)?;
    let short_id = job.short_id().to_owned();
    let mut attached = Attachment {
        input: Frames::new(File::open(job.input_path())?),
        output: Frames::new(job.output()?.into_inner()),
        answered: HashSet::new(),
        pending: VecDeque::new(),
        job,
        _lease: attachment,
    };
    tui::attachment::run(
        name.as_deref(),
        &short_id,
        &mut attached,
        settings,
        verbose,
        history,
    )
    .map(|open_agents| AttachOutcome::Detached(open_agents.then_some(id)))
}

pub(super) struct Frames {
    pub(super) reader: BufReader<File>,
    partial: Vec<u8>,
}

impl Frames {
    pub(super) fn new(file: File) -> Self {
        Self {
            reader: BufReader::new(file),
            partial: Vec::new(),
        }
    }

    pub(super) fn next(&mut self) -> io::Result<Option<Value>> {
        self.reader.read_until(b'\n', &mut self.partial)?;
        if !self.partial.ends_with(b"\n") {
            return Ok(None);
        }
        let frame = serde_json::from_slice(&self.partial)
            .unwrap_or_else(|_| json!(String::from_utf8_lossy(&self.partial).trim_end()));
        self.partial.clear();
        Ok(Some(frame))
    }
}
