use std::io;
use std::path::Path;

use noa_code_agent::{SavedSession, SessionResume, SessionSource};
use noa_code_tools::AskUserQuestion;
use serde_json::{Value, json};

use super::peek::{question_answer, question_option, question_response};
use super::{Job, idle, replies, shell_job};
use crate::{settings, tui};

pub(super) fn prompt_frame(prompt: &str, clipboard: Option<&tui::QueuedDraft>) -> Value {
    let content = clipboard.map_or_else(|| json!(prompt), tui::QueuedDraft::stream_content);
    let mut frame = json!({"type":"user","message":{"role":"user","content":content}});
    if let Some(clipboard) = clipboard {
        frame["noa_clipboard"] = clipboard.clipboard_layout();
    }
    frame
}

pub(super) fn encode_frame(frame: &Value) -> io::Result<Vec<u8>> {
    let mut data = serde_json::to_vec(frame)?;
    if frame["type"] == "user" && data.len() > crate::print_input::MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The prompt exceeds 10 MiB.",
        ));
    }
    data.push(b'\n');
    Ok(data)
}

pub(crate) fn reply(
    id: &str,
    prompt: &str,
    clipboard: Option<&tui::QueuedDraft>,
) -> io::Result<bool> {
    let job = Job::open(id)?;
    let _operation = job.operation()?;
    let job = Job::open(id)?;
    reply_if_active(&job, prompt, clipboard)
}

pub(crate) fn reply_to_peek_question(
    id: &str,
    displayed: &str,
    text: &str,
    option: Option<usize>,
) -> io::Result<()> {
    let job = Job::open(id)?;
    let _operation = job.operation()?;
    let job = Job::open(id)?;
    if !job.active()? {
        return Err(changed_question());
    }
    let Some((id, request)) = job.find_pending_approval(|pending| pending == displayed)? else {
        return Err(changed_question());
    };
    if request["tool_name"] != AskUserQuestion::NAME {
        return Err(changed_question());
    }
    let input = &request["input"];
    let choice = option
        .map(|index| question_option(input, index).ok_or_else(changed_question))
        .transpose()?;
    job.answer(&id, question_response(input, text, choice)?)
}

pub(super) fn changed_question() -> io::Error {
    io::Error::other("The pending question changed. Review it before answering.")
}

fn reply_if_active(
    job: &Job,
    prompt: &str,
    clipboard: Option<&tui::QueuedDraft>,
) -> io::Result<bool> {
    if job.is_shell()? {
        if clipboard.is_some() {
            return Err(io::Error::other("Shell jobs accept text input only."));
        }
        if !job.active()? {
            return Err(io::Error::other("This shell command has exited."));
        }
        shell_job::send(job, format!("{prompt}\r").as_bytes())?;
        return Ok(true);
    }
    idle::settle(job)?;
    if !job.active()? {
        return Ok(false);
    }
    if let Some((id, request)) = job.pending_approval()? {
        if clipboard.is_some() {
            return Err(io::Error::other(
                "Resolve the pending request before replying with an image.",
            ));
        }
        if request["tool_name"] == AskUserQuestion::NAME {
            job.answer(&id, question_answer(&request["input"], prompt)?)?;
        } else {
            return Err(io::Error::other(
                "Open the session to answer its pending request.",
            ));
        }
    } else {
        job.send(&prompt_frame(prompt, clipboard))?;
    }
    Ok(true)
}

pub(super) fn check_open_conversation(saved: &SavedSession) -> io::Result<()> {
    if saved
        .stop
        .as_ref()
        .is_some_and(noa_code_agent::is_conversation_ended)
    {
        return Err(io::Error::other(noa_code_agent::CONVERSATION_CLOSED));
    }
    Ok(())
}

pub(crate) enum ReplyOutcome {
    Sent,
    Deferred,
}

pub(crate) fn resume_reply(
    id: &str,
    prompt: &str,
    clipboard: Option<&tui::QueuedDraft>,
    mode: settings::LaunchMode,
    trusted_directory: Option<&Path>,
) -> io::Result<ReplyOutcome> {
    let job = Job::open(id)?;
    let _operation = job.operation()?;
    let job = Job::open(id)?;
    if reply_if_active(&job, prompt, clipboard)? {
        return Ok(ReplyOutcome::Sent);
    }
    let path = job.transcript()?.ok_or_else(|| {
        io::Error::other("This session has no saved transcript. Open it to start fresh.")
    })?;
    let frame = prompt_frame(prompt, clipboard);
    encode_frame(&frame)?;
    let source = match SessionResume::open(&path) {
        Ok(source) => source,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            if clipboard.is_none() && prompt.starts_with(['!', '/']) {
                return Err(io::Error::other("This conversation is already open."));
            }
            let source = SessionSource::open_live_fork(&path)?;
            check_open_conversation(source.snapshot())?;
            replies::defer(&job, &source, prompt, clipboard.is_some().then_some(frame))?;
            return Ok(ReplyOutcome::Deferred);
        }
        Err(error) => return Err(error),
    };
    let mode = job.wake_mode(source.snapshot(), mode, trusted_directory)?;
    job.spawn_saved(source, mode, Some(&frame))?;
    Ok(ReplyOutcome::Sent)
}
