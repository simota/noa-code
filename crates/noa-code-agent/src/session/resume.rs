use std::fs::OpenOptions;
use std::io::{self, Seek};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use noa_code_core::Block;
use noa_code_core::file_lock::{FileLock, INHERITED_LOCK_GRACE, LockError};
use serde_json::{Value, json};

use super::{
    Replay, SavedSession, Session, SessionConfig, SessionWorktree, color_record, invalid, journal,
    model_selection_record, new_session_file, normalize_session_name, private_file, replay,
    session_header, tools, write,
};

pub(crate) const SESSION_IN_USE: &str =
    "it is open in another noa-code process; exit it there with /exit, or choose another session";

pub struct SessionResume {
    pub(super) file: FileLock,
    pub(super) path: PathBuf,
    pub(super) replay: Replay,
}

impl SessionResume {
    pub fn create(path: &Path, config: &SessionConfig) -> io::Result<Self> {
        Self::create_with_prompt_state(path, config, false)
    }

    pub fn create_with_prompt_state(
        path: &Path,
        config: &SessionConfig,
        system_prompt_unrecorded: bool,
    ) -> io::Result<Self> {
        Self::create_with_session_flags(path, config, system_prompt_unrecorded, false)
    }

    pub fn create_with_session_flags(
        path: &Path,
        config: &SessionConfig,
        system_prompt_unrecorded: bool,
        code_mode: bool,
    ) -> io::Result<Self> {
        let header = session_header(config, system_prompt_unrecorded, code_mode)?;
        let (file, replay) = new_session_file(path, |file| {
            write(file, &header)?;
            file.rewind()?;
            replay(file, false)
        })?;
        Ok(Self {
            file,
            path: path.to_owned(),
            replay,
        })
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        let file = private_file(path, OpenOptions::new().read(true).append(true))?;
        let file =
            FileLock::exclusive_within(file, INHERITED_LOCK_GRACE).map_err(
                |error| match error {
                    LockError::Held(_) => io::Error::new(io::ErrorKind::WouldBlock, SESSION_IN_USE),
                    LockError::Failed(error) => error,
                },
            )?;
        let mut replay = replay(&*file, false)?;
        replay.load_session_time(path, &file);
        Ok(Self {
            file,
            path: path.to_owned(),
            replay,
        })
    }

    pub fn snapshot(&self) -> &SavedSession {
        &self.replay.snapshot
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn storage_identity(&self) -> io::Result<String> {
        journal::file_identity(&self.file)
    }

    fn repair_tail(&mut self) -> io::Result<()> {
        if self.replay.torn {
            self.file.set_len(self.replay.complete_bytes)?;
            self.file.sync_data()?;
            self.replay.torn = false;
        }
        Ok(())
    }

    fn append_record(&mut self, record: &Value) -> io::Result<()> {
        self.repair_tail()?;
        let previous = self.file.metadata()?.len();
        write(&mut self.file, record).inspect_err(|_| {
            self.replay.complete_bytes = previous;
            self.replay.torn = true;
        })
    }

    pub fn set_color(&mut self, color: Option<&str>) -> io::Result<()> {
        if self.replay.snapshot.context.color.as_deref() != color {
            self.append_record(&color_record(color))?;
            self.replay.snapshot.context.color = color.map(str::to_owned);
        }
        Ok(())
    }

    pub fn clear_goal(&mut self) -> io::Result<()> {
        if self.replay.snapshot.context.goal.is_some() {
            self.append_record(&json!({"session_goal":null}))?;
            self.replay.snapshot.context.goal = None;
        }
        Ok(())
    }

    pub fn rename(&mut self, name: &str) -> io::Result<()> {
        let name = normalize_session_name(name)?;
        if self.replay.snapshot.name.as_deref() != Some(&name) {
            self.append_record(&journal::name_record(&name))?;
            self.replay.snapshot.name = Some(name);
        }
        Ok(())
    }

    pub fn select_model(&mut self, model: &str, effort: &str) -> io::Result<()> {
        let config = &self.replay.snapshot.config;
        if config.model != model || config.effort != effort {
            self.append_record(&model_selection_record(model, effort))?;
            let config = &mut self.replay.snapshot.config;
            config.model = model.to_owned();
            config.effort = effort.to_owned();
        }
        Ok(())
    }

    pub fn prepare_background_copy(
        &mut self,
        name: &str,
        directory: Option<(&Path, &str)>,
    ) -> io::Result<()> {
        let name = normalize_session_name(name)?;
        if let Some((cwd, _)) = directory
            && (!cwd.is_absolute()
                || cwd.to_str().is_none()
                || self.replay.pending_tools.is_some()
                || self.replay.snapshot.context.worktree.is_some())
        {
            return Err(invalid("cannot relocate this copied conversation"));
        }
        self.append_record(&journal::name_record(&name))?;
        self.replay.snapshot.name = Some(name);
        if !self.replay.snapshot.context.scheduled_tasks.is_empty() {
            self.append_record(&json!({"scheduled_tasks": []}))?;
            self.replay.snapshot.context.scheduled_tasks.clear();
        }
        if self.replay.snapshot.context.active_scheduled_run.is_some() {
            self.append_record(&json!({"scheduled_run": null}))?;
            self.replay.snapshot.context.active_scheduled_run = None;
        }
        if let Some((cwd, system)) = directory {
            self.append_record(&journal::directory_record(cwd, system))?;
            self.relocate(cwd, system);
        }
        Ok(())
    }

    fn relocate(&mut self, cwd: &Path, system: &str) {
        let snapshot = &mut self.replay.snapshot;
        snapshot.config.cwd = cwd.to_owned();
        snapshot.config.system = system.to_owned();
        snapshot.context.instruction_range = None;
        snapshot.context.file_checkpoints.clear();
        self.replay.review_baseline = None;
    }

    pub fn bind_worktree(
        &mut self,
        worktree: SessionWorktree,
        directory: Option<(&Path, &str)>,
    ) -> io::Result<()> {
        if self.replay.snapshot.context.worktree.as_ref() == Some(&worktree) && directory.is_none()
        {
            return Ok(());
        }
        worktree.validate()?;
        let cwd = directory.map_or(self.replay.snapshot.config.cwd.as_path(), |(cwd, _)| cwd);
        if !cwd.starts_with(&worktree.root) || cwd.to_str().is_none() {
            return Err(invalid("session directory is outside the saved worktree"));
        }
        if directory.is_some() && self.replay.pending_tools.is_some() {
            return Err(invalid(
                "working directory changed before tool results completed",
            ));
        }
        self.append_record(&journal::worktree_record(Some(&worktree), directory))?;
        self.replay.snapshot.context.worktree = Some(worktree);
        if let Some((cwd, system)) = directory {
            self.relocate(cwd, system);
        }
        Ok(())
    }

    pub fn activate(mut self) -> io::Result<Session> {
        self.repair_tail()?;
        Ok(self.replay.into_session(Some((self.file, self.path))))
    }

    pub fn record_termination(mut self, bash_killed: bool) -> io::Result<()> {
        let snapshot = &self.replay.snapshot;
        if snapshot.messages.is_empty()
            || snapshot.completed_report.is_some()
            || snapshot.rejected_report.is_some()
            || snapshot
                .stop
                .as_ref()
                .is_some_and(crate::is_conversation_ended)
        {
            return Ok(());
        }
        let killed = if bash_killed {
            self.replay.pending_tools.as_ref().and_then(|batch| {
                snapshot.messages.last().and_then(|message| {
                    message
                        .blocks
                        .iter()
                        .filter_map(|block| match block {
                            Block::ToolCall { name, .. } => Some(name),
                            _ => None,
                        })
                        .enumerate()
                        .filter_map(|(index, name)| {
                            (name.eq_ignore_ascii_case("bash") && batch.dispatched(index))
                                .then_some(index)
                        })
                        .last()
                })
            })
        } else {
            None
        };
        self.repair_tail()?;
        if let Some(index) = killed {
            write(
                &mut self.file,
                &tools::result_record(
                    index,
                    "Bash command killed by SIGTERM.",
                    true,
                    None,
                    &[],
                    None,
                ),
            )?;
        }
        if self.replay.pending_tools.is_some() {
            write(&mut self.file, &tools::results_complete_record())?;
        }
        let transcript_millis = self
            .file
            .metadata()?
            .modified()?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        write(
            &mut self.file,
            &json!({"interrupted":true,"sigterm_transcript_millis":transcript_millis}),
        )
    }
}
