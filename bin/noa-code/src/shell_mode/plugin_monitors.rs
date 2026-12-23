use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_code_core::ToolContext;
use noa_code_tools::hooks::{ShellDirectory, with_shell_directory};
use noa_code_tools::{Bash, LocalPlugin, plugin_monitors::Definition};
use serde_json::json;
use tokio::sync::Mutex;

use super::{Tasks, start_command_monitor, tui};
use crate::settings::DirectorySettings;

pub(crate) struct PluginMonitors {
    tasks: Tasks,
    context: ToolContext,
    directories: DirectorySettings,
    registry: Option<PathBuf>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    bash: Option<Bash>,
    definitions: Vec<Declared>,
    running: BTreeMap<(String, String), String>,
    fired: BTreeSet<(String, String)>,
}

struct Declared {
    plugin: String,
    root: PathBuf,
    monitor: Definition,
}

impl PluginMonitors {
    pub(crate) fn new(
        tasks: Tasks,
        cwd: &Path,
        directories: &DirectorySettings,
        registry: Option<PathBuf>,
        plugins: &[LocalPlugin],
    ) -> Self {
        Self {
            tasks,
            context: ToolContext {
                cwd: cwd.to_owned(),
            },
            directories: directories.clone(),
            registry,
            state: Mutex::new(State {
                definitions: declarations(plugins),
                ..State::default()
            }),
        }
    }

    pub(crate) async fn enable(&self, bash: Bash) {
        let mut state = self.state.lock().await;
        state.bash = Some(bash);
        self.start_matching(&mut state, None).await;
    }

    pub(crate) async fn replace(&self, plugins: &[LocalPlugin]) {
        let mut state = self.state.lock().await;
        state.definitions = declarations(plugins);
        self.start_matching(&mut state, None).await;
    }

    pub(crate) async fn new_session(&self) {
        let mut state = self.state.lock().await;
        let tasks: Vec<_> = state.running.values().cloned().collect();
        self.tasks.stop_tasks_and_wait(&tasks).await;
        state.running.clear();
        state.fired.clear();
        self.start_matching(&mut state, None).await;
    }

    pub(crate) async fn skill_invoked(&self, name: &str) {
        let mut state = self.state.lock().await;
        self.start_matching(&mut state, Some(name)).await;
    }

    async fn start_matching(&self, state: &mut State, skill: Option<&str>) {
        let Some(bash) = state.bash.as_ref().filter(|bash| bash.monitor_available()) else {
            return;
        };
        for declared in &state.definitions {
            let trigger = &declared.monitor.when;
            let matches = match skill {
                Some(name) => trigger.strip_prefix("on-skill-invoke:") == Some(name),
                None => trigger == "always",
            };
            if !matches {
                continue;
            }
            let key = (declared.plugin.clone(), declared.monitor.name.clone());
            if state.fired.contains(&key)
                || state
                    .running
                    .get(&key)
                    .is_some_and(|id| self.tasks.task_is_running(id))
            {
                continue;
            }
            let directory = Arc::new(MonitorDirectory(self.directories.shell_directory()));
            match with_shell_directory(Some(directory), Box::pin(self.start(bash, declared))).await
            {
                Ok(id) => {
                    if skill.is_some() {
                        state.fired.insert(key.clone());
                    }
                    state.running.insert(key, id);
                }
                Err(error) => eprintln!(
                    "Cannot start plugin monitor {}: {}",
                    tui::safe_text(&format!("{}:{}", declared.plugin, declared.monitor.name)),
                    tui::safe_text(&error),
                ),
            }
        }
    }

    async fn start(&self, bash: &Bash, declared: &Declared) -> Result<String, String> {
        let monitor = &declared.monitor;
        if monitor.command.contains("${user_config.") {
            return Err("monitor commands cannot reference plugin user configuration".into());
        }
        let (prepared, description) = bash
            .prepare_monitor(
                json!({"command":monitor.command,"description":monitor.description}),
                3_600_000,
                &self.context,
            )
            .await
            .map_err(|output| output.content)?;
        let mut environment = vec![
            (
                "CLAUDE_PLUGIN_ROOT".into(),
                declared.root.to_string_lossy().into_owned(),
            ),
            (
                "CLAUDE_PROJECT_DIR".into(),
                noa_code_tools::project_root(&self.context.cwd)
                    .to_string_lossy()
                    .into_owned(),
            ),
        ];
        if monitor.command.contains("$CLAUDE_PLUGIN_DATA")
            || monitor.command.contains("${CLAUDE_PLUGIN_DATA}")
        {
            let registry = self
                .registry
                .as_deref()
                .ok_or("plugin data directory is unavailable")?;
            let path =
                data_directory(registry, &declared.plugin).map_err(|error| error.to_string())?;
            environment.push((
                "CLAUDE_PLUGIN_DATA".into(),
                path.to_string_lossy().into_owned(),
            ));
        }
        start_command_monitor(
            &self.tasks,
            prepared.with_environment(environment),
            description,
            None,
            &self.context,
        )
        .map(|(id, _)| id)
        .map_err(|error| error.to_string())
    }
}

fn declarations(plugins: &[LocalPlugin]) -> Vec<Declared> {
    plugins
        .iter()
        .flat_map(|plugin| {
            plugin.monitors().iter().cloned().map(|monitor| Declared {
                plugin: plugin
                    .id()
                    .map_or_else(|| plugin.name().to_owned(), str::to_owned),
                root: plugin.root().to_owned(),
                monitor,
            })
        })
        .collect()
}

fn data_directory(registry: &Path, plugin: &str) -> io::Result<PathBuf> {
    let key: String = plugin
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    fs::create_dir_all(registry)?;
    let data = registry.canonicalize()?.join("data");
    let path = data.join(key);
    for directory in [&data, &path] {
        match fs::create_dir(directory) {
            Ok(()) => {}
            Err(error)
                if error.kind() == ErrorKind::AlreadyExists
                    && directory.symlink_metadata()?.is_dir() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(path)
}

struct MonitorDirectory(Option<PathBuf>);

#[noa_code_core::async_trait]
impl ShellDirectory for MonitorDirectory {
    fn current(&self) -> Option<PathBuf> {
        self.0.clone()
    }

    async fn changed(&self, _old: &Path, _new: &Path) {}
}
