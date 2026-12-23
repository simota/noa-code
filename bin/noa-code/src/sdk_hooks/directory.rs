use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_code_core::async_trait;
use noa_code_tools::hooks::{HookEnvironmentFile, ShellDirectory};
use serde_json::{Value, json};
use tokio::task::JoinSet;

use super::callback::{Answer, Callback, invoke_callbacks};
use super::concurrent::join_in_order;
use super::output::nonempty_string;
use super::registration::Hooks;
use super::{CWD_CHANGED, DIRECTORY_ADDED};
use crate::configured_hooks::ConfiguredHook;
use crate::managed_sessions::random_session_id;
use crate::mcp::sdk::Host;
use crate::settings::DirectorySettings;

pub(crate) fn merge_watch_paths(
    paths: &mut Option<BTreeSet<PathBuf>>,
    output: &Value,
    event: &str,
) {
    let specific = &output["hookSpecificOutput"];
    if output["async"] != true
        && specific["hookEventName"] == event
        && let Some(watched) = specific["watchPaths"].as_array()
    {
        paths.get_or_insert_with(BTreeSet::new).extend(
            watched
                .iter()
                .filter_map(Value::as_str)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute()),
        );
    }
}

pub(crate) type PreparedDirectoryHook = (ConfiguredHook, io::Result<Option<HookEnvironmentFile>>);

pub(crate) async fn run_directory_commands(
    commands: Vec<PreparedDirectoryHook>,
    cwd: &Path,
    input: &Value,
) -> Vec<io::Result<Value>> {
    let input = Arc::<str>::from(format!("{input}\n"));
    let mut pending = JoinSet::new();
    for (index, (command, environment)) in commands.into_iter().enumerate() {
        let cwd = cwd.to_owned();
        let input = input.clone();
        pending.spawn(async move {
            let output = match environment {
                Ok(environment) => {
                    command
                        .directory_event(&cwd, input.as_bytes(), environment)
                        .await
                }
                Err(error) => Err(error),
            };
            (index, output)
        });
    }
    join_in_order(pending).await
}

pub(crate) struct MainShell {
    pub directories: DirectorySettings,
    pub input: Value,
    pub sdk: Option<(Hooks, Host)>,
}

#[async_trait]
impl ShellDirectory for MainShell {
    fn current(&self) -> Option<PathBuf> {
        self.directories.shell_directory()
    }

    async fn changed(&self, old: &Path, new: &Path) {
        let commands = self.directories.change_shell_directory(new);
        let mut input = json!({
            "session_id": self.input["session_id"],
            "transcript_path": self.input["transcript_path"],
            "hook_event_name": CWD_CHANGED,
            "cwd": new.to_string_lossy(),
            "old_cwd": old.to_string_lossy(),
            "new_cwd": new.to_string_lossy(),
        });
        for field in ["permission_mode", "agent_type"] {
            if let Some(value) = self.input.get(field) {
                input[field] = value.clone();
            }
        }
        let sdk = self
            .sdk
            .as_ref()
            .filter(|_| !self.directories.hooks_disabled())
            .map(|(hooks, host)| (hooks, host));
        self.directories
            .configure_file_watches(new, &input, sdk, None);
        let callbacks = async {
            if let Some((hooks, host)) = sdk {
                hooks
                    .directory_outputs(hooks.cwd_changed.iter(), host, &input)
                    .await
            } else {
                Vec::new()
            }
        };
        let (commands, callbacks) =
            tokio::join!(run_directory_commands(commands, new, &input), callbacks);
        let mut paths = None;
        for output in commands.into_iter().chain(callbacks.into_iter().map(Ok)) {
            match output {
                Ok(output) => {
                    merge_watch_paths(&mut paths, &output, CWD_CHANGED);
                    if output["async"] != true
                        && let Some(message) = nonempty_string(&output["systemMessage"])
                    {
                        self.directories
                            .directory_notice(format!("{CWD_CHANGED}: {message}"));
                    }
                }
                Err(error) => self
                    .directories
                    .directory_notice(format!("{CWD_CHANGED} hook failed: {error}")),
            }
        }
        if paths.is_some() {
            self.directories
                .configure_file_watches(new, &input, sdk, paths);
        }
    }
}

impl Hooks {
    pub(crate) async fn file_changed(&self, host: &Host, name: &str, input: &Value) -> Vec<Value> {
        let callbacks = self
            .file_changed
            .iter()
            .filter(|callback| callback.matches(name));
        self.directory_outputs(callbacks, host, input).await
    }

    pub(crate) fn repo_root_registered(&self, host: &Host, mut input: Value, directory: &Path) {
        let source = crate::settings::DirectorySource::RegisterRepoRoot.name();
        let callbacks: Vec<_> = self
            .directory_added
            .iter()
            .filter(|callback| callback.matches(source))
            .cloned()
            .collect();
        if callbacks.is_empty() {
            return;
        }
        let host = host.clone();
        let session = input["session_id"]
            .as_str()
            .expect("SDK directory hook session");
        if input["transcript_path"] == "" {
            input["transcript_path"] = json!(crate::sdk_transcript_path(session, None));
        }
        input["hook_event_name"] = json!(DIRECTORY_ADDED);
        input["directory"] = json!(directory);
        input["source"] = json!(source);
        tokio::spawn(async move {
            if let Ok(id) = random_session_id() {
                let _ = invoke_callbacks(callbacks.iter(), &host, &input, Some(&id), None).await;
            }
        });
    }

    async fn directory_outputs<'a>(
        &self,
        callbacks: impl Iterator<Item = &'a Callback>,
        host: &Host,
        input: &Value,
    ) -> Vec<Value> {
        let Ok(Some(answers)) = invoke_callbacks(callbacks, host, input, None, None).await else {
            return Vec::new();
        };
        answers
            .into_iter()
            .filter_map(|(_, answer)| match answer {
                Answer::Output(output) => Some(output),
                Answer::Failed | Answer::TimedOut => None,
            })
            .collect()
    }
}
