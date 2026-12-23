use std::io;
use std::path::Path;
use std::sync::Arc;

use noa_code_agent::SessionJournal;

use super::Controls;
use crate::auto_permission::Fallback;
use crate::auto_permission::git_amend::SessionCommits;

impl Controls {
    pub(crate) fn git_commits(&self, session: &str) -> SessionCommits {
        self.git_commits
            .lock()
            .expect("Git commit sessions")
            .entry(session.to_owned())
            .or_default()
            .clone()
    }

    pub(crate) fn bind_git_history(&self, session: &str, commits: SessionCommits) {
        self.git_commits
            .lock()
            .expect("Git commit sessions")
            .insert(session.to_owned(), commits);
    }

    pub(crate) fn attach_git_history(
        &self,
        session: &str,
        journal: &SessionJournal,
        state: &Path,
    ) -> io::Result<()> {
        let identity = journal.storage_identity()?;
        if let Some(transcript) = identity.as_deref().or_else(|| journal.source_identity()) {
            self.git_commits
                .lock()
                .expect("Git commit sessions")
                .entry(session.to_owned())
                .or_default()
                .attach(state, transcript, identity.is_some())?;
        }
        Ok(())
    }

    pub(crate) fn auto_fallback(&self, session: &str) -> Arc<tokio::sync::Mutex<Fallback>> {
        self.auto_fallback
            .lock()
            .expect("auto mode session")
            .state(session)
    }

    pub(crate) fn reset_removal_timeouts(&self) {
        *self.removal_timeouts.write().expect("removal timeouts") = Arc::default();
    }

    pub(crate) fn removal_timeouts(&self) -> Arc<tokio::sync::Mutex<u8>> {
        self.removal_timeouts
            .read()
            .expect("removal timeouts")
            .clone()
    }
}
