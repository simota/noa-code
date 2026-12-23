use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noa_code_agent::SessionJournal;
use serde_json::json;

use crate::configured_hooks::ConfiguredHook;
use crate::managed_sessions;
use crate::managed_sessions::Store;
use crate::sdk_hooks::{
    CompactEvent, CompactTrigger, DIRECTORY_ADDED, EndReason, SESSION_END, SESSION_END_TIMEOUT,
    session_end_timeout_override,
};

use super::session_hooks::SessionHooks;
use super::{DirectorySettings, DirectorySource, watch};

impl DirectorySettings {
    pub fn has_compaction_hooks(&self) -> bool {
        self.any_hooks(|hooks| !hooks.compact_hooks.is_empty())
    }

    pub fn compaction_hooks(
        &self,
        event: CompactEvent,
        trigger: CompactTrigger,
    ) -> impl Iterator<Item = ConfiguredHook> {
        self.matching_hooks(
            |hooks| &hooks.compact_hooks,
            |(e, t, _)| *e == event && *t == trigger,
        )
        .map(|(_, _, command)| command)
    }

    pub fn session_end_budget(&self, reason: EndReason) -> Duration {
        session_end_timeout_override().unwrap_or_else(|| {
            self.end_hooks_for(reason)
                .filter_map(|hook| hook.timeout())
                .max()
                .unwrap_or_default()
                .clamp(SESSION_END_TIMEOUT, Duration::from_secs(60))
        })
    }

    fn end_hooks_for(&self, reason: EndReason) -> impl Iterator<Item = ConfiguredHook> {
        self.matching_hooks(|hooks| &hooks.end_hooks, |(event, _)| *event == reason)
            .map(|(_, command)| command)
    }

    pub fn stop_file_watches(&self) {
        let mut state = self.current.lock().expect("hook session");
        state.generation = state.generation.wrapping_add(1);
        state.watch = watch::SessionWatch::default();
    }

    pub(crate) async fn finish_observer_hooks(&self, budget: Duration) {
        let mut observations =
            std::mem::take(&mut self.current.lock().expect("hook session").observer_hooks);
        if !observations.is_empty() {
            let work = async { while observations.join_next().await.is_some() {} };
            if tokio::time::timeout(budget, work).await.is_err() {
                observations.shutdown().await;
            }
        }
    }

    pub async fn end_session(&self, cwd: &Path, reason: EndReason) {
        self.finish_observer_hooks(self.session_end_budget(reason))
            .await;
        let mut commands = self.end_hooks_for(reason).peekable();
        if commands.peek().is_none() {
            return;
        }
        let input = {
            let state = self.current.lock().expect("hook session");
            format!(
                "{}\n",
                json!({
                    "session_id": state.id,
                    "transcript_path": state.transcript.as_deref().map(Path::to_string_lossy).unwrap_or_default(),
                    "cwd": cwd,
                    "hook_event_name": SESSION_END,
                    "reason": reason.name(),
                })
            )
        };
        let default_timeout = session_end_timeout_override().unwrap_or(SESSION_END_TIMEOUT);
        let input = Arc::<str>::from(input);
        let mut pending = tokio::task::JoinSet::new();
        for command in commands {
            let cwd = cwd.to_owned();
            let input = input.clone();
            pending.spawn(async move {
                command
                    .run_with_default_timeout(&cwd, input.as_bytes(), default_timeout)
                    .await
            });
        }
        let work = async { while pending.join_next().await.is_some() {} };
        if tokio::time::timeout(self.session_end_budget(reason), work)
            .await
            .is_err()
        {
            pending.shutdown().await;
        }
    }

    pub fn start_session(
        &self,
        path: Option<&Path>,
        id: Option<&str>,
        managed: bool,
        print: bool,
    ) -> io::Result<()> {
        let runtime = self.hook_runtime();
        self.skill_hooks.write().expect("skill hooks").clear();
        if id.is_none()
            && !self.enabled()
            && !self.has_lifecycle_hooks()
            && self.status_command().is_none()
        {
            let shell_id = path
                .and_then(managed_sessions::id_from_transcript)
                .map_or_else(managed_sessions::random_session_id, Ok)?;
            let mut state = self.current.lock().expect("hook session");
            state.id.clear();
            state.transcript = path.map(std::path::absolute).transpose()?;
            state.last_user_prompt_id = None;
            state.watch = watch::SessionWatch::default();
            state.post_model_switch = None;
            state.generation = state.generation.wrapping_add(1);
            state.print = print;
            state.shell_directory = None;
            state.workspace_directory_recorder = None;
            state.pending_workspace_directories.clear();
            runtime.bind_hook_session(None);
            self.shell_environment.session_id().set(Some(&shell_id));
            return Ok(());
        }
        let id = id
            .map(str::to_owned)
            .or_else(|| path.and_then(managed_sessions::id_from_transcript))
            .map_or_else(managed_sessions::random_session_id, Ok)?;
        let transcript = match path {
            Some(path) => Some(std::path::absolute(path)?),
            None if managed => Some(Store::from_environment()?.transcript_path(&id, print)),
            None if self.has_lifecycle_hooks() => Store::from_environment()
                .ok()
                .map(|store| store.transcript_path(&id, print)),
            None => None,
        };
        let mut state = self.current.lock().expect("hook session");
        runtime.bind_hook_session(Some(&id));
        let shell_id = id.clone();
        *state = SessionHooks {
            id,
            generation: state.generation.wrapping_add(1),
            transcript,
            print,
            observer_callback_input: state.observer_callback_input.take(),
            ..SessionHooks::default()
        };
        self.shell_environment.reset();
        self.shell_environment.session_id().set(Some(&shell_id));
        Ok(())
    }

    pub(crate) fn transcript(&self) -> Option<PathBuf> {
        self.current
            .lock()
            .expect("hook session")
            .transcript
            .clone()
    }

    pub fn shell_session_id(&self) -> Option<String> {
        self.shell_environment.session_id().current()
    }

    pub fn set_transcript(&self, path: PathBuf) {
        self.current.lock().expect("hook session").transcript = Some(path);
    }

    pub(crate) fn bind_workspace_directory_history(
        &self,
        journal: &SessionJournal,
    ) -> io::Result<()> {
        let record = journal.workspace_directory_recorder();
        let mut session = self.current.lock().expect("hook session");
        for directory in &session.pending_workspace_directories {
            record(directory)?;
        }
        session.pending_workspace_directories.clear();
        session.workspace_directory_recorder = Some(Box::new(record));
        Ok(())
    }

    pub(crate) fn record_workspace_directory(&self, directory: &Path) -> io::Result<()> {
        let mut session = self.current.lock().expect("hook session");
        if let Some(record) = &session.workspace_directory_recorder {
            record(directory)
        } else {
            session
                .pending_workspace_directories
                .insert(directory.to_owned());
            Ok(())
        }
    }

    pub fn session_id(&self) -> Option<String> {
        (self.enabled() || self.has_lifecycle_hooks() || self.status_command().is_some())
            .then(|| self.current_session_id())
            .flatten()
    }

    pub(crate) fn current_session_id(&self) -> Option<String> {
        let current = self.current.lock().expect("hook session");
        (!current.id.is_empty()).then(|| current.id.clone())
    }

    pub(crate) fn hook_session_generation(&self) -> u64 {
        self.current.lock().expect("hook session").generation
    }

    pub fn has_lifecycle_hooks(&self) -> bool {
        self.any_hooks(|hooks| {
            !(hooks.tool_hooks.is_empty()
                && hooks.turn_hooks.is_empty()
                && hooks.start_hooks.is_empty()
                && hooks.end_hooks.is_empty()
                && hooks.compact_hooks.is_empty()
                && hooks.task_hooks.is_empty()
                && hooks.worktree_hooks.is_empty()
                && hooks.cwd_hooks.is_empty()
                && hooks.file_hooks.is_empty())
        }) || self.mods().handles("prompt.submit")
    }

    pub fn notify_added(&self, cwd: &Path, directory: &Path, source: DirectorySource) {
        if !self.enabled() {
            return;
        }
        let (id, generation, input) = {
            let state = self.current.lock().expect("hook session");
            (
                state.id.clone(),
                state.generation,
                format!(
                    "{}\n",
                    json!({
                        "session_id": state.id,
                        "transcript_path": state.transcript.as_deref().map(Path::to_string_lossy).unwrap_or_default(),
                        "cwd": cwd.to_string_lossy(),
                        "hook_event_name": DIRECTORY_ADDED,
                        "directory": directory.to_string_lossy(),
                        "source": source.name(),
                    })
                ),
            )
        };
        let input = Arc::<str>::from(input);
        for (_, hook) in self.matching_hooks(|hooks| &hooks.hooks, |(event, _)| *event == source) {
            let current = self.current.clone();
            let cwd = cwd.to_owned();
            let id = id.clone();
            let input = input.clone();
            tokio::spawn(async move {
                let result = hook.run(&cwd, input.as_bytes()).await;
                if source == DirectorySource::RegisterRepoRoot {
                    return;
                }
                let mut state = current.lock().expect("hook session");
                if state.id != id || state.generation != generation {
                    return;
                }
                match result {
                    Ok(Some(message)) if !message.trim().is_empty() => {
                        if state.messages.len() == 20 {
                            state.messages.pop_front();
                        }
                        state
                            .messages
                            .push_back(message.chars().take(16_000).collect());
                    }
                    Err(_) => state.failed = state.failed.saturating_add(1),
                    Ok(_) => {}
                }
            });
        }
    }

    pub fn take_results(&self) -> (VecDeque<String>, usize) {
        let mut state = self.current.lock().expect("hook session");
        (
            std::mem::take(&mut state.messages),
            std::mem::take(&mut state.failed),
        )
    }
}
