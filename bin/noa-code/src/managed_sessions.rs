use std::collections::HashSet;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use noa_code_agent::{Session, normalize_session_name};

use crate::background_sessions::{self, BackgroundTranscriptState};

const INTERACTIVE: &str = "interactive.jsonl";
const HEADLESS: &str = "print.jsonl";
const CHILD: &str = "child.jsonl";
pub(crate) const CHILD_PERSISTENCE_DISABLED: &str = "NOA_CODE_CHILD_NO_SESSION_PERSISTENCE";

fn switch(name: &str) -> bool {
    crate::settings::process_environment(name)
        .is_some_and(|value| crate::settings::enabled_switch(&value))
}

fn child_session() -> bool {
    switch("CLAUDE_CODE_CHILD_SESSION") && !switch("CLAUDE_CODE_FORCE_SESSION_PERSISTENCE")
}

pub(crate) fn skip_prompt_history() -> bool {
    switch("CLAUDE_CODE_SKIP_PROMPT_HISTORY")
}

pub(crate) fn child_persistence_disabled() -> bool {
    child_session() && switch(CHILD_PERSISTENCE_DISABLED)
}

pub struct Store(PathBuf);

pub(crate) enum Selection {
    Found(PathBuf),
    Ambiguous(Vec<(PathBuf, bool)>),
}

pub(crate) enum LatestSession {
    Saved { path: PathBuf, skipped: usize },
    RunningHandoff(String),
}

pub struct Destination(PathBuf);

impl Destination {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Destination {
    fn drop(&mut self) {
        let _ = fs::remove_dir(self.0.parent().expect("session has a directory"));
    }
}

pub fn parse_session_id(value: &str) -> Result<String, &'static str> {
    if value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
    {
        Ok(value.to_ascii_lowercase())
    } else {
        Err("expected a UUID")
    }
}

pub fn id_from_transcript(path: &Path) -> Option<String> {
    if matches!(path.file_name()?.to_str()?, INTERACTIVE | HEADLESS | CHILD) {
        parse_session_id(path.parent()?.file_name()?.to_str()?).ok()
    } else {
        None
    }
}

pub fn random_session_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = u128::from_be_bytes(bytes);
    Ok(format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        hex >> 96,
        (hex >> 80) & 0xffff,
        (hex >> 64) & 0xffff,
        (hex >> 48) & 0xffff,
        hex & 0xffff_ffff_ffff,
    ))
}

impl Store {
    pub fn from_environment() -> io::Result<Self> {
        Ok(Self::from_state_directory(&state_directory()?))
    }

    pub(crate) fn from_state_directory(state: &Path) -> Self {
        Self(state.join("sessions"))
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.0
    }

    pub fn transcript_path(&self, id: &str, print: bool) -> PathBuf {
        let filename = if print {
            HEADLESS
        } else if child_session() {
            CHILD
        } else {
            INTERACTIVE
        };
        self.0.join(id).join(filename)
    }

    pub fn reserve(&self, id: Option<&str>, print: bool) -> io::Result<Destination> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.0)?;
        let id = match id {
            Some(id) => id.to_owned(),
            None => random_session_id()?,
        };
        let path = self.transcript_path(&id, print);
        let dir = path.parent().expect("session transcript directory");
        DirBuilder::new().mode(0o700).create(dir)?;
        Ok(Destination(path))
    }

    pub fn resolve(&self, id: &str) -> io::Result<PathBuf> {
        let dir = self.0.join(id);
        if fs::symlink_metadata(&dir)?.is_dir() {
            for name in [INTERACTIVE, HEADLESS, CHILD] {
                let path = dir.join(name);
                if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
                    return Ok(path);
                }
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no session transcript",
        ))
    }

    pub fn latest(
        &self,
        cwd: &Path,
        include_print: bool,
        report_running_handoff: bool,
        skip_in_use: bool,
    ) -> io::Result<Option<LatestSession>> {
        let background = background_sessions::conversation_transcripts(self.state())?;
        let mut candidates = self.transcript_files(include_print)?;
        candidates.extend(background.iter().filter_map(|(path, state)| match state {
            BackgroundTranscriptState::Finished => transcript_metadata(path),
            BackgroundTranscriptState::RunningHandoff(_) if report_running_handoff => {
                transcript_metadata(path)
            }
            _ => None,
        }));
        let mut newest_in_use = None;
        let mut skipped = HashSet::new();
        let free = recent_first(candidates).into_iter().find_map(|path| {
            let eligible = Session::belongs_to_workspace(&path, cwd).unwrap_or(false)
                && (include_print
                    || Session::read_initial_prompt(&path).is_ok_and(|prompt| {
                        prompt.is_none_or(|prompt| crate::tui::split_command(&prompt).0 != "/loop")
                    }));
            if !eligible {
                return None;
            }
            let state = if background.is_empty() {
                None
            } else {
                background.get(&path.canonicalize().ok()?)
            };
            match state {
                Some(BackgroundTranscriptState::RunningHandoff(id)) if report_running_handoff => {
                    if !skipped.is_empty() {
                        skipped.insert(path.canonicalize().ok()?);
                        return None;
                    }
                    Some(LatestSession::RunningHandoff(id.clone()))
                }
                Some(
                    BackgroundTranscriptState::RunningHandoff(_)
                    | BackgroundTranscriptState::Unfinished,
                ) => None,
                Some(BackgroundTranscriptState::Finished) | None => {
                    if skip_in_use
                        && Session::held_elsewhere(&path, skipped.is_empty()).unwrap_or(false)
                    {
                        skipped.insert(path.canonicalize().ok()?);
                        newest_in_use.get_or_insert(path);
                        return None;
                    }
                    Some(LatestSession::Saved {
                        path,
                        skipped: skipped.len(),
                    })
                }
            }
        });
        Ok(free.or_else(|| newest_in_use.map(|path| LatestSession::Saved { path, skipped: 0 })))
    }

    fn state(&self) -> &Path {
        self.0.parent().expect("session state directory")
    }

    pub(crate) fn select(&self, cwd: &Path, choice: &str) -> io::Result<Selection> {
        if let Ok(id) = parse_session_id(choice) {
            match self.resolve(&id) {
                Ok(path) => return Ok(Selection::Found(path)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            if let Some(path) = background_sessions::conversation_transcript(self.state(), &id)? {
                return Ok(Selection::Found(path));
            }
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("No conversation found with session ID: {id}"),
            ));
        }
        let name = normalize_session_name(choice)?;
        let repository = crate::worktree::Repository::open(cwd).ok();
        let mut matches: Vec<_> = self
            .resume_candidates(true)?
            .into_iter()
            .filter(|(path, _)| {
                Session::read_name_or_title(path)
                    .is_ok_and(|saved| saved.as_deref() == Some(name.as_str()))
                    && (Session::belongs_to_workspace(path, cwd).unwrap_or(false)
                        || repository.as_ref().is_some_and(|repository| {
                            Session::inspect(path)
                                .is_ok_and(|session| repository.contains_directory(&session.cwd))
                        }))
            })
            .collect();
        match matches.len() {
            0 => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no matching session ID or name",
            )),
            1 => Ok(Selection::Found(
                matches.pop().expect("one matching session").0,
            )),
            _ => Ok(Selection::Ambiguous(matches)),
        }
    }

    pub(crate) fn sessions_for_picker(
        &self,
        cwd: &Path,
        repository: Option<&crate::worktree::Repository>,
        all_projects: bool,
    ) -> io::Result<Vec<(PathBuf, bool)>> {
        Ok(self
            .resume_candidates(false)?
            .into_iter()
            .filter(|(path, _)| {
                (all_projects
                    || Session::belongs_to_workspace(path, cwd).unwrap_or(false)
                    || repository.is_some_and(|repository| {
                        Session::inspect(path)
                            .is_ok_and(|session| repository.contains_directory(&session.cwd))
                    }))
                    && Session::read_initial_prompt(path).is_ok_and(|prompt| {
                        prompt.is_none_or(|prompt| crate::tui::split_command(&prompt).0 != "/loop")
                    })
            })
            .collect())
    }

    fn resume_candidates(&self, include_print: bool) -> io::Result<Vec<(PathBuf, bool)>> {
        let background = background_sessions::conversation_transcripts(self.state())?;
        let mut candidates = self.transcript_files(include_print)?;
        candidates.extend(
            background
                .keys()
                .filter_map(|path| transcript_metadata(path)),
        );
        let mut seen = HashSet::new();
        Ok(recent_first(candidates)
            .into_iter()
            .filter_map(|path| {
                let canonical = path.canonicalize().ok()?;
                let is_background = background.contains_key(&canonical);
                seen.insert(canonical).then_some((path, is_background))
            })
            .collect())
    }

    pub fn in_workspace(&self, cwd: &Path) -> io::Result<Vec<PathBuf>> {
        Ok(self
            .paths(true)?
            .into_iter()
            .filter(|path| Session::belongs_to_workspace(path, cwd).unwrap_or(false))
            .collect())
    }

    pub fn shell_commands(&self, cwd: &Path) -> io::Result<Vec<String>> {
        let mut commands = Vec::new();
        for path in self.paths(false)? {
            if Session::inspect(&path).is_ok_and(|config| config.cwd == cwd)
                && let Ok(saved) = Session::read(&path)
                && saved.config.cwd == cwd
            {
                commands.extend(
                    crate::shell_mode::recorded_commands(&saved.messages, &saved.task_inputs)
                        .into_iter()
                        .rev(),
                );
            }
        }
        Ok(commands)
    }

    pub fn paths(&self, include_print: bool) -> io::Result<Vec<PathBuf>> {
        self.transcript_files(include_print).map(recent_first)
    }

    fn transcript_files(
        &self,
        include_print: bool,
    ) -> io::Result<Vec<(Option<SystemTime>, PathBuf)>> {
        let entries = match fs::read_dir(&self.0) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut candidates = Vec::new();
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir()
                || !entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| parse_session_id(name).is_ok())
            {
                continue;
            }
            let dir = entry.path();
            for name in [INTERACTIVE, HEADLESS] {
                if !include_print && name == HEADLESS {
                    continue;
                }
                let path = dir.join(name);
                candidates.extend(transcript_metadata(&path));
            }
        }
        Ok(candidates)
    }
}

fn transcript_metadata(path: &Path) -> Option<(Option<SystemTime>, PathBuf)> {
    let meta = fs::symlink_metadata(path).ok()?;
    meta.is_file()
        .then(|| (meta.modified().ok(), path.to_owned()))
}

fn recent_first(mut candidates: Vec<(Option<SystemTime>, PathBuf)>) -> Vec<PathBuf> {
    candidates.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter_map(|(_, path)| seen.insert(path.clone()).then_some(path))
        .collect()
}

pub fn state_directory() -> io::Result<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".local/state")))
        .map(|state| state.join("noa-code"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no user state directory"))
}

pub(crate) fn first_interactive_launch() -> io::Result<bool> {
    let state = state_directory()?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&state)?;
    match File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(state.join("interactive-started"))
    {
        Ok(_) => Ok(Store(state.join("sessions")).paths(false)?.is_empty()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use noa_code_agent::{MessageLog, SessionConfig, TaskInput};
    use noa_code_core::{Block, Message, Role, StopReason};

    use super::*;

    #[test]
    fn shell_history_reads_only_local_interactive_shell_entries() {
        let store = Store(std::env::temp_dir().join(random_session_id().unwrap()));
        let work = store.0.join("work");
        let other = store.0.join("other");
        for (cwd, print, command, direct) in [
            (&work, false, "echo first", true),
            (&other, false, "echo other project", true),
            (&work, true, "echo print", true),
            (&work, false, "echo ordinary prompt", false),
            (&work, false, "echo 'a & b'", true),
        ] {
            let dest = store.reserve(None, print).unwrap();
            let config = SessionConfig {
                cwd: cwd.clone(),
                provider: "anthropic".into(),
                model: "claude-test".into(),
                effort: "high".into(),
                permissions: "workspace-write".into(),
                compaction: true,
                system: "system".into(),
                agent: None,
            };
            let mut journal = Session::create(dest.path(), config).unwrap().into_journal();
            let text = format!("! {command}");
            journal.set_next_task(Some(TaskInput {
                text: text.clone(),
                findings: None,
                handoff: None,
                checkpoint: None,
                message_uuid: None,
                turn_effort: None,
                invoked_skills: Vec::new(),
            }));
            let blocks = if direct {
                vec![
                    Block::Text(format!(
                        "<bash-input>{}</bash-input>",
                        command.replace('&', "&amp;")
                    )),
                    Block::Text("<bash-stdout></bash-stdout><bash-stderr></bash-stderr>".into()),
                ]
            } else {
                vec![Block::Text(text)]
            };
            journal
                .append(
                    &Message {
                        role: Role::User,
                        blocks,
                    },
                    Some(&StopReason::EndTurn),
                )
                .unwrap();
        }
        let mut commands = store.shell_commands(&work).unwrap();
        fs::remove_dir_all(&store.0).unwrap();
        commands.sort_unstable();
        assert_eq!(commands, ["echo 'a & b'", "echo first"]);
    }
}
