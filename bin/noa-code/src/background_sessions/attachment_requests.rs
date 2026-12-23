use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;
use std::{fs, io};

use noa_code_agent::{SavedSession, Session};
use serde_json::{Value, json};

use super::attachment::Attachment;
use super::file_links::FileLinkClient;
use super::record_cache::{FOCUSED_TRANSCRIPTS, cached_record};
use super::workers::stop;
use super::{CANCEL_LOOP_WAKEUP, Job, KILL_AGENTS, MODEL_PICKER, RECALL_QUEUE, SESSION_STATUS};
use crate::{managed_sessions, tui};

impl Attachment {
    pub(crate) fn interrupt(&self) -> io::Result<()> {
        self.job.send(&json!({
            "type":"control_request", "request_id":managed_sessions::random_session_id()?,
            "request":{"subtype":"interrupt"},
        }))
    }

    pub(crate) fn recall_queue(&self, empty_editor: bool) -> io::Result<String> {
        let id = managed_sessions::random_session_id()?;
        self.job.send(&json!({
            "type":"control_request", "request_id":id,
            "request":{"subtype":RECALL_QUEUE,"empty_editor":empty_editor,"clipboard_references":true},
        }))?;
        Ok(id)
    }

    pub(crate) fn recalled_clipboard(&self, reference: &Value) -> io::Result<tui::QueuedDraft> {
        crate::print_input::read_recalled_clipboard(self.input.reader.get_ref(), reference)
    }

    pub(crate) fn model_picker(&self, choice: Option<tui::SettingChoice>) -> io::Result<String> {
        if !self.job.active()? {
            return Err(io::Error::other("This session has stopped."));
        }
        let id = managed_sessions::random_session_id()?;
        let mut request = json!({"subtype":MODEL_PICKER});
        if let Some(choice) = choice {
            request["choice"] = json!([choice.value, choice.save, choice.effort]);
        }
        self.job
            .send(&json!({"type":"control_request", "request_id":id, "request":request}))?;
        Ok(id)
    }

    pub(crate) fn session_status(&self) -> io::Result<String> {
        self.session_report(json!({"subtype":SESSION_STATUS}))
    }

    pub(crate) fn context_usage(&self) -> io::Result<String> {
        self.session_report(json!({"subtype":"get_context_usage","detail":"summary"}))
    }

    pub(crate) fn kill_agents(&self) -> io::Result<String> {
        self.session_report(json!({"subtype":KILL_AGENTS}))
    }

    pub(crate) fn resolve_file_link(&self, path: &Path) -> io::Result<String> {
        self.job.resolve_file_link(path)
    }

    pub(crate) fn file_links(&self) -> FileLinkClient {
        FileLinkClient {
            job: Job {
                directory: self.job.directory.clone(),
                run: self.job.run.clone(),
            },
            replies: None,
        }
    }

    fn session_report(&self, request: Value) -> io::Result<String> {
        self.job.request(request)
    }

    pub(crate) fn cancel_wakeup(&self) -> io::Result<String> {
        let id = managed_sessions::random_session_id()?;
        self.job.send(&json!({
            "type":"control_request", "request_id":id,
            "request":{"subtype":CANCEL_LOOP_WAKEUP},
        }))?;
        Ok(id)
    }

    pub(crate) fn stop(&self) -> io::Result<()> {
        stop(self.job.id())
    }

    pub(crate) fn saved(&self) -> io::Result<Option<SavedSession>> {
        self.job
            .transcript()?
            .map(|path| Session::read(&path))
            .transpose()
    }

    pub(crate) fn transcript_updates(
        &self,
    ) -> impl FnMut() -> io::Result<Option<SavedSession>> + '_ {
        let mut previous = None;
        move || {
            let Some(path) = self.job.transcript()? else {
                return Ok(None);
            };
            let metadata = fs::metadata(&path)?;
            let revision = (
                (metadata.dev(), metadata.ino()),
                metadata.len(),
                (metadata.ctime(), metadata.ctime_nsec()),
            );
            if previous
                .as_ref()
                .is_some_and(|(watched, version)| watched == &path && *version == revision)
            {
                return Ok(None);
            }
            let saved = Session::read(&path)?;
            previous = Some((path, revision));
            Ok(Some(saved))
        }
    }

    pub(crate) fn focus_content(&self) -> io::Result<Option<Arc<tui::transcript::FocusContent>>> {
        let Some(path) = self.job.transcript()? else {
            return Ok(None);
        };
        cached_record(path, &FOCUSED_TRANSCRIPTS, |path| {
            let saved = Session::read(path)?;
            let transcript = tui::transcript::Transcript::from_saved(&saved);
            Ok(Some(Arc::new(transcript.focus_content())))
        })
    }
}
