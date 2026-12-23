use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use noa_code_tools::hooks::{ShellEnvironment, ShellEnvironmentScope, matches_event};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use crate::configured_hooks::{ConfiguredHook, register_hook};

use crate::mcp::sdk::Host;
use crate::sdk_hooks::{
    FILE_CHANGED, Hooks, PreparedDirectoryHook, merge_watch_paths, run_directory_commands,
};

use super::SessionHooks;

#[derive(Default)]
pub(super) struct SessionWatch {
    state: Arc<Mutex<State>>,
    task: Option<JoinHandle<()>>,
}

pub(super) struct Source {
    pub session: Weak<Mutex<SessionHooks>>,
    pub generation: u64,
    pub interactive: bool,
    pub cwd: PathBuf,
    pub commands: Vec<(String, ConfiguredHook)>,
    pub environment: ShellEnvironment,
}

#[derive(Default)]
struct State {
    input: Value,
    sdk: Option<(Hooks, Host)>,
    sdk_enabled: bool,
    fixed: BTreeSet<PathBuf>,
    dynamic: BTreeSet<PathBuf>,
    files: BTreeMap<PathBuf, Option<Stamp>>,
    notices: VecDeque<String>,
}

impl SessionWatch {
    pub(super) fn rebase(&mut self) -> Value {
        let (previous, input) = {
            let mut state = self.state.lock().expect("file watches");
            (
                State {
                    sdk: state.sdk.clone(),
                    dynamic: std::mem::take(&mut state.dynamic),
                    files: std::mem::take(&mut state.files),
                    notices: std::mem::take(&mut state.notices),
                    ..State::default()
                },
                std::mem::take(&mut state.input),
            )
        };
        *self = Self {
            state: Arc::new(Mutex::new(previous)),
            task: None,
        };
        input
    }

    pub(super) fn add_notice(&self, notice: String) {
        self.state.lock().expect("file watches").notice(notice);
    }
    pub(super) fn configure(
        &mut self,
        source: Source,
        input: &Value,
        sdk: Option<(&Hooks, &Host)>,
        sdk_enabled: bool,
        paths: Option<BTreeSet<PathBuf>>,
    ) {
        let mut state = self.state.lock().expect("file watches");
        state.input = json!({
            "session_id": input["session_id"],
            "transcript_path": input["transcript_path"],
            "cwd": source.cwd.to_string_lossy(),
        });
        for field in ["permission_mode", "agent_type", "effort"] {
            if let Some(value) = input.get(field) {
                state.input[field] = value.clone();
            }
        }
        if let Some((hooks, host)) = sdk {
            state.sdk = Some((hooks.clone(), host.clone()));
        }
        state.sdk_enabled = sdk_enabled;
        if source.commands.is_empty()
            && state
                .active_sdk()
                .is_none_or(|(hooks, _)| !hooks.has_file_changed())
        {
            state.fixed.clear();
            state.files.clear();
            return;
        }
        state.fixed = source
            .commands
            .iter()
            .map(|(matcher, _)| matcher.as_str())
            .chain(
                state
                    .active_sdk()
                    .into_iter()
                    .flat_map(|(hooks, _)| hooks.file_change_matchers()),
            )
            .flat_map(|matcher| matcher.split('|'))
            .filter(|path| !path.is_empty())
            .map(|path| source.cwd.join(path))
            .collect();
        if let Some(paths) = paths {
            state.dynamic = paths;
        }
        state.refresh_paths();
        if self.task.is_none() && !state.files.is_empty() {
            let state = self.state.clone();
            self.task = Some(tokio::spawn(source.watch(state)));
        }
    }

    pub(super) fn active(&self) -> bool {
        let state = self.state.lock().expect("file watches");
        !state.notices.is_empty() || self.task.is_some() && !state.files.is_empty()
    }

    pub(super) fn take_notices(&self) -> VecDeque<String> {
        std::mem::take(&mut self.state.lock().expect("file watches").notices)
    }

    pub(super) fn has_notices(&self) -> bool {
        !self.state.lock().expect("file watches").notices.is_empty()
    }
}

impl Drop for SessionWatch {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

impl State {
    fn active_sdk(&self) -> Option<&(Hooks, Host)> {
        self.sdk.as_ref().filter(|_| self.sdk_enabled)
    }

    fn refresh_paths(&mut self) {
        self.files
            .retain(|path, _| self.fixed.contains(path) || self.dynamic.contains(path));
        for path in self.fixed.union(&self.dynamic) {
            self.files
                .entry(path.clone())
                .or_insert_with(|| Stamp::at(path).unwrap_or_default());
        }
    }

    fn changes(&mut self) -> Vec<(PathBuf, &'static str)> {
        let mut events = Vec::new();
        for (path, previous) in &mut self.files {
            let Ok(current) = Stamp::at(path) else {
                continue;
            };
            if current != *previous {
                let event = match (previous.is_some(), current.is_some()) {
                    (false, true) => "add",
                    (true, false) => "unlink",
                    _ => "change",
                };
                *previous = current;
                events.push((path.clone(), event));
            }
        }
        events
    }

    fn notice(&mut self, text: String) {
        if self.notices.len() == 20 {
            self.notices.pop_front();
        }
        self.notices.push_back(text.chars().take(16_000).collect());
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Stamp {
    id: (u64, u64),
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    pub(crate) fn at(path: &Path) -> io::Result<Option<Self>> {
        match fs::metadata(path) {
            Ok(info) => Ok(info.is_file().then(|| Self {
                id: (info.dev(), info.ino()),
                size: info.len(),
                modified: (info.mtime(), info.mtime_nsec()),
                changed: (info.ctime(), info.ctime_nsec()),
            })),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
}

impl Source {
    async fn watch(self, state: Arc<Mutex<State>>) {
        let mut poll = tokio::time::interval(Duration::from_millis(100));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            poll.tick().await;
            let events = state.lock().expect("file watches").changes();
            for (path, kind) in events {
                let Some(name) = path.file_name() else {
                    continue;
                };
                let name = name.to_string_lossy();
                let (mut input, sdk) = {
                    let state = state.lock().expect("file watches");
                    if !state.files.contains_key(&path) {
                        continue;
                    }
                    (state.input.clone(), state.active_sdk().cloned())
                };
                let Some(session) = self.session.upgrade() else {
                    return;
                };
                let commands = {
                    let session = session.lock().expect("hook session");
                    if session.generation != self.generation {
                        return;
                    }
                    if let Some(path) = &session.transcript {
                        input["transcript_path"] = json!(path);
                    }
                    self.prepare_commands(&name)
                };
                drop(session);
                input["hook_event_name"] = json!(FILE_CHANGED);
                input["file_path"] = json!(path.to_string_lossy());
                input["event"] = json!(kind);
                let commands = run_directory_commands(commands, &self.cwd, &input);
                let callbacks = async {
                    match sdk {
                        Some((hooks, host)) => hooks.file_changed(&host, &name, &input).await,
                        None => Vec::new(),
                    }
                };
                let (commands, callbacks) = tokio::join!(commands, callbacks);
                let mut paths = None;
                let mut state = state.lock().expect("file watches");
                for response in commands.into_iter().chain(callbacks.into_iter().map(Ok)) {
                    match response {
                        Ok(output) => {
                            merge_watch_paths(&mut paths, &output, FILE_CHANGED);
                            if self.interactive
                                && output["async"] != true
                                && let Some(message) = output["systemMessage"]
                                    .as_str()
                                    .filter(|text| !text.trim().is_empty())
                            {
                                state.notice(format!("{FILE_CHANGED}: {message}"));
                            }
                        }
                        Err(error) if self.interactive => {
                            state.notice(format!("{FILE_CHANGED} hook failed: {error}"))
                        }
                        Err(_) => {}
                    }
                }
                if let Some(paths) = paths {
                    state.dynamic = paths;
                    state.refresh_paths();
                }
            }
        }
    }

    fn prepare_commands(&self, name: &str) -> Vec<PreparedDirectoryHook> {
        let mut selected = Vec::new();
        for (matcher, command) in &self.commands {
            if matches_event(matcher, name) {
                register_hook(
                    &mut selected,
                    command.clone(),
                    |hook| Some(hook),
                    |hook| hook,
                );
            }
        }
        selected
            .into_iter()
            .map(|command| {
                let environment =
                    command.environment_file(&self.environment, ShellEnvironmentScope::Directory);
                (command, environment)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_dynamic_watches_keeps_fixed_paths_and_drops_old_paths() {
        let root = noa_code_tools::tempdir().unwrap();
        let fixed = root.path().join("fixed");
        let old = root.path().join("old");
        let next = root.path().join("replacement");
        fs::write(&fixed, "original").unwrap();
        fs::write(&old, "discard").unwrap();

        let mut state = State {
            fixed: BTreeSet::from([fixed.clone()]),
            dynamic: BTreeSet::from([old.clone()]),
            ..State::default()
        };
        state.refresh_paths();
        state.dynamic = BTreeSet::from([next.clone()]);
        state.refresh_paths();

        fs::write(&fixed, "modified contents").unwrap();
        fs::remove_file(&old).unwrap();
        fs::write(&next, "new file").unwrap();
        assert_eq!(state.changes(), [(fixed, "change"), (next, "add")]);
    }
}
