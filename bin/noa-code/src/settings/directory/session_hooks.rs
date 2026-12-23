use std::collections::{BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::model_switch_hooks::PostSwitchOutput;

use super::hook_commands::HookCommands;
use super::hook_settings::{HookRegistration, HookSettings};
use super::watch;

#[derive(Default)]
pub(super) struct LiveHooks {
    pub(super) flags: Value,
    pub(super) agent: Map<String, Value>,
    pub(super) flag_dir: PathBuf,
    pub(super) agent_dir: PathBuf,
    pub(super) compiled: Option<(Arc<HookSettings>, HookCommands)>,
}

impl LiveHooks {
    pub(super) fn commands<'a>(&'a mut self, base: &'a Arc<HookSettings>) -> &'a HookCommands {
        if base.locked
            || (self.flags.as_object().is_none_or(Map::is_empty) && self.agent.is_empty())
        {
            self.compiled = None;
            return &base.commands;
        }
        if self
            .compiled
            .as_ref()
            .is_none_or(|(previous, _)| !Arc::ptr_eq(previous, base))
        {
            let mut commands = base.commands.clone();
            for (hooks, cwd, source) in [
                (self.flags.clone(), &self.flag_dir, "Session (--hooks)"),
                (
                    Value::Object(self.agent.clone()),
                    &self.agent_dir,
                    "Agent profile",
                ),
            ] {
                commands.register(
                    &Map::from_iter([("hooks".into(), hooks)]),
                    cwd,
                    None,
                    HookRegistration::Settings { managed: false },
                    (source, None),
                );
            }
            self.compiled = Some((base.clone(), commands));
        }
        &self.compiled.as_ref().expect("compiled hooks").1
    }
}

type WorkspaceDirectoryRecorder = Box<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;

#[derive(Default)]
pub(super) struct SessionHooks {
    pub(super) id: String,
    pub(super) generation: u64,
    pub(super) transcript: Option<PathBuf>,
    pub(super) workspace_directory_recorder: Option<WorkspaceDirectoryRecorder>,
    pub(super) pending_workspace_directories: BTreeSet<PathBuf>,
    pub(super) messages: VecDeque<String>,
    pub(super) model_switch_messages: Vec<String>,
    pub(super) hook_prompt_id: Option<String>,
    pub(super) last_hook_prompt_id: Option<String>,
    pub(super) last_user_prompt_id: Option<String>,
    pub(super) post_model_switch: Option<tokio::sync::watch::Receiver<Option<PostSwitchOutput>>>,
    pub(super) failed: usize,
    pub(super) print: bool,
    pub(super) watch: watch::SessionWatch,
    pub(super) shell_directory: Option<PathBuf>,
    pub(super) observer_hooks: JoinSet<()>,
    pub(super) observer_callback_input: Option<mpsc::UnboundedSender<Value>>,
}

pub(crate) struct ActiveHookPrompt {
    pub(super) session: Arc<Mutex<SessionHooks>>,
    pub(super) id: String,
}

impl Drop for ActiveHookPrompt {
    fn drop(&mut self) {
        let mut session = self.session.lock().expect("hook session");
        if session.hook_prompt_id.as_ref() == Some(&self.id) {
            session.hook_prompt_id = None;
        }
    }
}

impl SessionHooks {
    pub(super) fn hook_input(&self, cwd: &Path) -> Value {
        json!({
            "session_id": self.id,
            "transcript_path": self.transcript.as_deref().map(Path::to_string_lossy).unwrap_or_default(),
            "cwd": cwd,
        })
    }
}
