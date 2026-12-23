use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::{fs, io};

use noa_code_core::file_lock::FileLock;
use noa_code_tools::AskUserQuestion;
use serde_json::Value;

use super::AgentViewResult;
use super::attach::Frames;
use super::attachment_decisions::{approval_prompt, approval_request};
use super::listing::rename;
use super::{ACTIVE_SUBAGENTS, ATTACHED_PERMISSION, Job, PEER_REVIEW_DISPLAYED};
use crate::settings;

pub(crate) struct Attachment {
    pub(super) job: Job,
    pub(super) _lease: FileLock,
    pub(super) input: Frames,
    pub(super) output: Frames,
    pub(super) answered: HashSet<String>,
    pub(super) pending: VecDeque<Value>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttachmentState {
    Running,
    Permission,
    Question,
    Idle,
    Stopped,
    Done,
    Error,
}

impl AttachmentState {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Permission | Self::Question => "Needs input",
            Self::Idle => "Idle",
            Self::Stopped | Self::Done | Self::Error => "Stopped",
        }
    }
}

impl Attachment {
    pub(crate) fn diff_request_pipe(&self) -> PathBuf {
        self.job.path(crate::review::attached::REQUEST_PIPE)
    }

    pub(crate) fn side_question_socket(&self) -> io::Result<PathBuf> {
        let record = self
            .job
            .path(crate::side_questions::attached::SOCKET_RECORD);
        fs::read(record).map(|path| PathBuf::from(OsString::from_vec(path)))
    }

    pub(crate) fn file_preview_request_pipe(&self) -> PathBuf {
        self.job
            .path(crate::tui::file_preview::attached::REQUEST_PIPE)
    }

    pub(crate) fn stash_job(&self) -> &Job {
        &self.job
    }

    pub(crate) fn rename(&self, name: &str) -> io::Result<String> {
        rename(self.job.id(), name)?;
        noa_code_agent::normalize_session_name(name)
    }

    pub(super) fn read_answers(&mut self) -> io::Result<()> {
        while let Some(value) = self.input.next()? {
            if value["type"] == "control_response"
                && let Some(id) = value["response"]["request_id"].as_str()
            {
                self.answered.insert(id.to_owned());
            }
        }
        self.pending.retain(|value| {
            value["request_id"]
                .as_str()
                .is_some_and(|id| !self.answered.contains(id))
        });
        Ok(())
    }

    pub(crate) fn poll(&mut self) -> io::Result<Vec<Value>> {
        self.read_answers()?;
        let mut result = Vec::new();
        while result.len() < 128
            && let Some(value) = self.output.next()?
        {
            match value["type"].as_str() {
                Some("control_request")
                    if approval_request(&value["request"])
                        && value["request_id"]
                            .as_str()
                            .is_some_and(|id| !self.answered.contains(id)) =>
                {
                    self.pending.push_back(value.clone());
                }
                Some("control_cancel_request") => {
                    self.pending
                        .retain(|request| request["request_id"] != value["request_id"]);
                }
                _ => (),
            }
            result.push(value);
        }
        Ok(result)
    }

    pub(crate) fn status(&self) -> io::Result<(AttachmentState, bool)> {
        if !self.job.active()? {
            let state = match self.job.exit_state().as_deref().map(str::trim_end) {
                Some("done") => AttachmentState::Done,
                Some("failed") => AttachmentState::Error,
                _ => AttachmentState::Stopped,
            };
            return Ok((state, false));
        }
        let state = if let Some(frame) = self.pending.front() {
            if frame["request"]["tool_name"] == AskUserQuestion::NAME {
                AttachmentState::Question
            } else {
                AttachmentState::Permission
            }
        } else if matches!(
            fs::read_to_string(self.job.path("activity")).as_deref(),
            Ok("idle")
        ) {
            AttachmentState::Idle
        } else {
            AttachmentState::Running
        };
        Ok((state, self.job.path(ACTIVE_SUBAGENTS).is_file()))
    }

    pub(crate) fn last_result(&self) -> Option<AgentViewResult> {
        self.job.last_result()
    }

    pub(crate) fn pending_prompt(&self) -> Option<(&str, String, bool)> {
        let frame = self.pending.front()?;
        let request = &frame["request"];
        Some((
            frame["request_id"].as_str().expect("approval ID"),
            approval_prompt(request),
            request["tool_name"] != AskUserQuestion::NAME,
        ))
    }

    pub(crate) fn pending_permission_supports_comments(&self) -> bool {
        self.pending
            .front()
            .is_some_and(|frame| frame["request"][ATTACHED_PERMISSION] == true)
    }

    pub(crate) fn pending_peer_review(&self) -> bool {
        self.pending.front().is_some_and(|frame| {
            frame["request"]["subtype"] == crate::peer_messaging::ATTACHED_REVIEW
        })
    }

    pub(crate) fn mark_peer_review_displayed(&self) -> io::Result<()> {
        let Some(display_id) = self
            .pending
            .front()
            .filter(|frame| frame["request"]["subtype"] == crate::peer_messaging::ATTACHED_REVIEW)
            .and_then(|frame| frame["request"]["display_id"].as_str())
        else {
            return Ok(());
        };
        let path = self.job.path(PEER_REVIEW_DISPLAYED);
        if settings::read_personal_file(&path, &self.job.run)?.as_deref()
            != Some(display_id.as_bytes())
        {
            settings::replace_file_contents(&path, display_id)?;
        }
        Ok(())
    }
}
