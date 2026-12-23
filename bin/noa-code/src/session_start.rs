use std::io;
use std::path::Path;

use noa_code_agent::{
    InstructionSources, SavedSession, Session, SessionConfig, SessionResume, SessionSource,
    relocated_system_contexts,
};
use noa_code_core::StopReason;

use crate::compaction_report::CompactionReport;
use crate::providers::SelectedModel;
use crate::runtime::Turn;
use crate::settings::InstructionSettings;
use crate::{goal, sdk_hooks, sessions, tui};

pub(crate) enum SessionStart<'a> {
    Fresh,
    InPlace(SessionResume),
    Fork(SessionSource, &'a Path),
    Detached(SessionSource),
    Handoff(SessionSource),
}

pub(crate) enum Execution {
    Task(Result<Turn, noa_code_core::ModelError>),
    Compaction(io::Result<CompactionReport>),
    PromptHook(sdk_hooks::Stop, Vec<serde_json::Value>),
    SkillShellFailed(tui::SkillShellFailure),
}

impl<'a> SessionStart<'a> {
    pub(crate) fn prepare(
        resume: Option<&'a Path>,
        destination: Option<&'a Path>,
        handoff: bool,
        no_persistence: bool,
        live_fork: bool,
    ) -> Result<Self, String> {
        let Some(path) = resume else {
            return Ok(Self::Fresh);
        };
        let fork_source = || {
            if live_fork {
                SessionSource::open_live_fork(path)
            } else {
                SessionSource::open(path)
            }
        };
        let input = if handoff {
            SessionSource::open(path).map(Self::Handoff)
        } else if no_persistence {
            fork_source().map(Self::Detached)
        } else if let Some(destination) = destination {
            fork_source().map(|source| Self::Fork(source, destination))
        } else {
            SessionResume::open(path).map(Self::InPlace)
        };
        input.map_err(|error| format!("cannot resume {}: {error}", path.display()))
    }

    pub(crate) fn config(&self) -> Option<&SessionConfig> {
        match self {
            Self::InPlace(saved) => Some(&saved.snapshot().config),
            Self::Fork(source, _) | Self::Detached(source) | Self::Handoff(source) => {
                Some(&source.snapshot().config)
            }
            Self::Fresh => None,
        }
    }

    pub(crate) fn recorded_report(&self) -> Option<(&StopReason, &str)> {
        let saved = self.continuing_snapshot()?;
        Some((
            saved.stop.as_ref()?,
            saved
                .completed_report
                .as_deref()
                .or(saved.rejected_report.as_deref())?,
        ))
    }

    pub(crate) fn continuing_snapshot(&self) -> Option<&SavedSession> {
        Some(match self {
            Self::InPlace(saved) => saved.snapshot(),
            Self::Fork(source, _) | Self::Detached(source) => source.snapshot(),
            Self::Fresh | Self::Handoff(_) => return None,
        })
    }

    pub(crate) fn has_paused_turn(&self) -> bool {
        self.continuing_snapshot().is_some_and(|saved| {
            saved.stop == Some(StopReason::Continue)
                && saved.context.remaining_model_requests.is_some()
        })
    }

    fn fork(source: SessionSource, path: &Path) -> Result<SessionResume, String> {
        let head = sessions::checkpoint_head(&source.snapshot().context.file_checkpoints);
        sessions::copy_with_checkpoints(head.as_deref(), || source.fork_for_resume(path))
            .map_err(|e| format!("cannot fork into {}: {e}", path.display()))
    }

    pub(crate) fn prepare_background_copy(
        &mut self,
        name: &str,
        directory: Option<(&Path, &str)>,
    ) -> Result<(), String> {
        let Self::Fork(source, path) = std::mem::replace(self, Self::Fresh) else {
            return Err("No prepared foreground copy.".into());
        };
        let mut session = Self::fork(source, path)?;
        session
            .prepare_background_copy(name, directory)
            .map_err(|error| error.to_string())?;
        *self = Self::InPlace(session);
        Ok(())
    }

    pub(crate) fn set_color(
        &mut self,
        color: Option<&str>,
        create: impl FnOnce() -> Result<Option<SessionResume>, String>,
    ) -> Result<(), String> {
        if matches!(self, Self::Fork(..)) {
            let Self::Fork(source, path) = std::mem::replace(self, Self::Fresh) else {
                unreachable!("prepared session fork");
            };
            *self = Self::InPlace(Self::fork(source, path)?);
        }
        if matches!(self, Self::Fresh | Self::Handoff(_))
            && let Some(saved) = create()?
        {
            *self = Self::InPlace(saved);
        }
        if let Self::InPlace(saved) = self {
            saved
                .set_color(color)
                .map_err(|error| format!("cannot save session color: {error}"))?;
        }
        Ok(())
    }

    pub(crate) fn clear_goal(&mut self) -> Result<String, String> {
        let Some(condition) = self
            .continuing_snapshot()
            .and_then(|saved| saved.context.goal.clone())
        else {
            return Ok(goal::EMPTY.into());
        };
        if matches!(self, Self::Fork(..)) {
            let Self::Fork(source, path) = std::mem::replace(self, Self::Fresh) else {
                unreachable!("prepared session fork");
            };
            *self = Self::InPlace(Self::fork(source, path)?);
        }
        if let Self::InPlace(saved) = self {
            saved
                .clear_goal()
                .map_err(|error| format!("cannot clear goal: {error}"))?;
        }
        Ok(format!("Goal cleared: {}", tui::safe_text(&condition)))
    }

    pub(crate) fn bind_worktree(
        &mut self,
        worktree: &noa_code_agent::SessionWorktree,
        directory: Option<(&Path, &str)>,
    ) -> Result<(), String> {
        if matches!(self, Self::Fork(..)) {
            let Self::Fork(source, path) = std::mem::replace(self, Self::Fresh) else {
                unreachable!("prepared session fork");
            };
            *self = Self::InPlace(Self::fork(source, path)?);
        }
        if let Self::InPlace(saved) = self {
            saved
                .bind_worktree(worktree.clone(), directory)
                .map_err(|error| format!("cannot save session worktree: {error}"))?;
        }
        Ok(())
    }

    pub(crate) fn activate(self) -> Result<Option<Session>, String> {
        match self {
            Self::InPlace(saved) => {
                let path = saved.path().to_owned();
                saved
                    .activate()
                    .map(Some)
                    .map_err(|e| format!("cannot resume {}: {e}", path.display()))
            }
            Self::Fork(source, path) => Self::fork(source, path)?
                .activate()
                .map(Some)
                .map_err(|e| format!("cannot resume {}: {e}", path.display())),
            Self::Detached(source) => Ok(Some(source.without_persistence())),
            Self::Fresh | Self::Handoff(_) => Ok(None),
        }
    }

    pub(crate) fn record_configured_model(
        self,
        selection: Option<SelectedModel>,
    ) -> Result<(), String> {
        let Some(selection) = selection else {
            return Ok(());
        };
        if !matches!(self, Self::InPlace(..) | Self::Fork(..)) {
            return Ok(());
        }
        let config = self.config().expect("resumable session config");
        if config.model == selection.model && config.effort == selection.effort {
            return Ok(());
        }
        self.activate()?
            .expect("resumable session")
            .into_journal()
            .select_model(&selection.model, &selection.effort)
            .map_err(|error| format!("cannot save model selection: {error}"))
    }
}

pub(crate) fn check_saved_instruction_sources(
    text: &str,
    instructions: &InstructionSettings,
) -> Result<(), String> {
    let saved_sources = InstructionSources::saved(text);
    if instructions.disabled && saved_sources != InstructionSources::default() {
        return Err(
            "this session contains saved instructions; use --handoff to start a fresh context with instruction loading disabled".into(),
        );
    }
    if !instructions.sources.includes(saved_sources) {
        return Err(
            "this session contains instructions excluded by --setting-sources; use --handoff for a fresh context".into(),
        );
    }
    if (saved_sources.project || saved_sources.local) && !instructions.trusted {
        return Err(
            "this session contains trusted project instructions; use --trust-project-instructions to reuse its snapshot, or --handoff for a fresh context"
                .into(),
        );
    }
    Ok(())
}

pub(crate) fn check_relocated_system_contexts(
    messages: &[noa_code_core::Message],
    instructions: &InstructionSettings,
) -> Result<bool, String> {
    relocated_system_contexts(messages).try_fold(false, |_, context| {
        check_saved_instruction_sources(context, instructions)?;
        Ok(true)
    })
}
