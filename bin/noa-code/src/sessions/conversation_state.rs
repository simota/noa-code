use std::collections::BTreeSet;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use noa_code_agent::{
    COMPACTED_REPORT, Outcome, PARTIALLY_COMPACTED_REPORT, Session, SessionConfig, SessionJournal,
    normalize_session_name,
};
use noa_code_core::{Block, StopReason};

use super::{
    Text, checkpoint_head, classify, copy_with_checkpoints, first_user_task, with_task_inputs,
};
use crate::managed_sessions::{Store, id_from_transcript};
use crate::runtime::Turn;

pub(crate) struct ConversationState {
    pub(crate) route: Option<crate::routing::Route>,
    pub(crate) history: crate::runtime::History,
    pub(crate) report: Option<String>,
    pub(crate) journal: SessionJournal,
    pub(crate) rejected_edits: crate::tui::transcript::RejectedEdits,
    pub(crate) notices: crate::tui::transcript::Notices,
    pub(crate) visited_transcripts: BTreeSet<String>,
    pub(crate) persistence_disabled: bool,
}

impl ConversationState {
    pub(crate) fn new(session: Option<Session>) -> Self {
        Self::with_prompt_state(session, false)
    }

    pub(crate) fn with_prompt_state(
        session: Option<Session>,
        system_prompt_unrecorded: bool,
    ) -> Self {
        let mut state = match session {
            Some(mut file) => Self {
                route: None,
                history: (std::mem::take(&mut file.messages), file.stop.take()),
                report: file.completed_report.take().or(file.rejected_report.take()),
                journal: file.into_journal(),
                rejected_edits: Default::default(),
                notices: Default::default(),
                visited_transcripts: BTreeSet::new(),
                persistence_disabled: false,
            },
            None => Self {
                route: None,
                history: Default::default(),
                report: None,
                journal: SessionJournal::with_unrecorded_system_prompt(system_prompt_unrecorded),
                rejected_edits: Default::default(),
                notices: Default::default(),
                visited_transcripts: BTreeSet::new(),
                persistence_disabled: false,
            },
        };
        let recorder = state.journal.begin_session_timing();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    match recorder.record() {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(error) => {
                            eprintln!("Cannot checkpoint session duration: {error}");
                            break;
                        }
                    }
                }
            });
        }
        state
    }

    fn current_transcript_identity(&self) -> Option<String> {
        self.journal
            .source_identity()
            .map(str::to_owned)
            .or_else(|| self.journal.storage_identity().ok().flatten())
    }

    fn remember_current_transcript(&mut self) {
        if let Some(identity) = self.current_transcript_identity() {
            self.visited_transcripts.insert(identity);
        }
    }

    pub(crate) fn switch_conversation(&mut self, mut next: Self) {
        self.remember_current_transcript();
        next.visited_transcripts = std::mem::take(&mut self.visited_transcripts);
        next.persistence_disabled = self.persistence_disabled;
        *self = next;
    }

    pub(crate) fn carry_visited_transcripts(&self, command: &mut std::process::Command) {
        let current = self.current_transcript_identity();
        for identity in self.visited_transcripts.iter().chain(current.iter()) {
            command.arg(format!("--visited-transcript={identity}"));
        }
    }

    pub(crate) fn save_managed(
        &mut self,
        store: &Store,
        config: &SessionConfig,
        id: Option<&str>,
        print: bool,
    ) -> io::Result<()> {
        self.check_persistence()?;
        let destination = store.reserve(id, print)?;
        self.save(destination.path(), config)
    }

    pub(crate) fn save(&mut self, path: &Path, config: &SessionConfig) -> io::Result<()> {
        self.check_persistence()?;
        if !self.journal.is_saved() {
            self.record_git_branch(&config.cwd)?;
        }
        let head = self
            .journal
            .is_saved()
            .then(|| checkpoint_head(&self.journal.context().file_checkpoints))
            .flatten();
        copy_with_checkpoints(head.as_deref(), || {
            self.journal.save(path, config, &self.history.0)
        })
    }

    pub(crate) fn record_git_branch(&mut self, cwd: &Path) -> io::Result<()> {
        self.journal
            .record_git_branch(crate::worktree::current_branch(cwd).as_deref())
    }

    pub(crate) fn clear(
        &mut self,
        config: &SessionConfig,
        name: &str,
        save_unsaved: bool,
        first_id: Option<&str>,
        system_prompt_unrecorded: bool,
    ) -> io::Result<Option<PathBuf>> {
        let name = (!name.is_empty())
            .then(|| normalize_session_name(name))
            .transpose()?;
        if save_unsaved
            && !self.persistence_disabled
            && !self.journal.is_saved()
            && !self.history.0.is_empty()
        {
            self.save_managed(&Store::from_environment()?, config, first_id, false)?;
        }
        if let Some(name) = name.as_deref()
            && self.journal.is_saved()
        {
            self.journal.rename(name)?;
        }
        let previous = self.journal.path().map(Path::to_owned);
        let worktree = self.journal.context().worktree.clone();
        let mut next = Self::with_prompt_state(None, system_prompt_unrecorded);
        if name.is_none()
            && let Some(name) = self.journal.name()
        {
            next.journal.rename(&name)?;
        }
        self.switch_conversation(next);
        if let Some(worktree) = worktree {
            self.journal.bind_worktree(worktree, None)?;
        }
        Ok(previous)
    }

    pub(crate) fn branch(
        &mut self,
        config: &SessionConfig,
        name: &str,
        first_id: Option<&str>,
    ) -> io::Result<(String, PathBuf)> {
        self.check_persistence()?;
        if self.history.0.is_empty() {
            return Err(io::Error::other(
                "send a task before branching a conversation",
            ));
        }
        let name = if name.is_empty() {
            first_user_task(&self.history.0, self.journal.task_inputs()).and_then(|prompt| {
                let prompt = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
                let prompt = normalize_session_name(&prompt).ok()?;
                let label: String = prompt.chars().take(100).collect();
                Some(format!("{} (Branch)", label.trim_end()))
            })
        } else {
            Some(normalize_session_name(name)?)
        };
        let store = Store::from_environment()?;
        if !self.journal.is_saved() {
            self.save_managed(&store, config, first_id, false)?;
        }
        let original = self.journal.path().expect("saved session path").to_owned();
        let destination = store.reserve(None, false)?;
        let id = id_from_transcript(destination.path()).expect("managed session UUID");
        let name = name.unwrap_or_else(|| format!("Branch {}", &id[..8]));
        let head = checkpoint_head(&self.journal.context().file_checkpoints);
        self.remember_current_transcript();
        copy_with_checkpoints(head.as_deref(), || {
            self.journal.branch(destination.path(), &name)
        })?;
        Ok((id, original))
    }

    pub(crate) fn check_persistence(&self) -> io::Result<()> {
        if self.persistence_disabled {
            Err(io::Error::other("Session persistence is disabled."))
        } else {
            Ok(())
        }
    }

    pub(crate) fn compact(&mut self, summary: String) -> io::Result<()> {
        self.journal.compact(self.history.0.len(), summary)?;
        self.history.1 = Some(StopReason::EndTurn);
        self.report = Some(COMPACTED_REPORT.into());
        Ok(())
    }

    pub(crate) fn local_gc_if_enabled(&mut self) -> io::Result<bool> {
        if std::env::var_os("CLAUDE_CODE_TRANSCRIPT_LOCAL_GC").is_some_and(|value| value == "1") {
            self.journal
                .local_gc(SessionJournal::TRANSCRIPT_LOCAL_GC_MIN_BYTES)
        } else {
            Ok(false)
        }
    }

    pub(crate) fn rewind(&mut self, before: usize) -> io::Result<()> {
        self.journal.rewind(&mut self.history.0, before)?;
        self.rejected_edits.truncate(before);
        self.notices.truncate(before);
        self.history.1 = (before > 0).then_some(StopReason::EndTurn);
        self.report = None;
        Ok(())
    }

    pub(crate) fn summarize(&mut self, range: Range<usize>, summary: String) -> io::Result<()> {
        self.journal.summarize(&self.history.0, range, summary)?;
        self.history.1 = Some(StopReason::EndTurn);
        self.report = Some(PARTIALLY_COMPACTED_REPORT.into());
        Ok(())
    }

    pub(crate) fn rewind_prompts(&self) -> Vec<(usize, String, Option<String>)> {
        with_task_inputs(&self.history.0, self.journal.task_inputs())
            .enumerate()
            .filter(|(_, (message, _))| message.has_user_input())
            .filter_map(|(before, (message, input))| {
                let prompt = input.map(|task| task.text.clone()).or_else(|| {
                    let mut parts = message
                        .blocks
                        .iter()
                        .filter_map(|block| {
                            if let Block::Text(text) = block
                                && let Text::Task { text, .. } = classify(text)
                            {
                                return Some(text);
                            }
                            None
                        })
                        .peekable();
                    if parts.peek().is_some() {
                        Some(parts.collect::<Vec<_>>().join("\n"))
                    } else if !message.has_user_text() {
                        Some(String::new())
                    } else {
                        None
                    }
                })?;
                Some((
                    before,
                    prompt,
                    input.and_then(|task| task.checkpoint.clone()),
                ))
            })
            .collect()
    }

    pub(crate) fn finish(&mut self, turn: Turn, already_full: bool) -> io::Result<Outcome> {
        let (mut outcome, reported) = match turn {
            Turn::Finished(outcome) => {
                match &outcome.stop {
                    StopReason::EndTurn => self.journal.complete(&outcome.final_text)?,
                    StopReason::Interrupted => self.journal.interrupt()?,
                    StopReason::ContextExceeded if !already_full => {
                        self.journal.context_exceeded()?
                    }
                    _ => {}
                }
                let reported = outcome.stop == StopReason::EndTurn;
                (outcome, reported)
            }
            Turn::Rejected(mut outcome, reason) => {
                self.journal
                    .reject_completion(reason, &outcome.final_text)?;
                outcome.stop = StopReason::Other(reason.into());
                (outcome, true)
            }
        };
        self.history = (
            std::mem::take(&mut outcome.messages),
            Some(outcome.stop.clone()),
        );
        self.report = reported.then(|| outcome.final_text.clone());
        Ok(outcome)
    }
}
