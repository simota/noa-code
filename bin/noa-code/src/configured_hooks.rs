use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use noa_code_tools::hooks::{
    CommandHook, HookEnvironmentFile, HookOnce, PreCompactOutput, ShellEnvironment,
    ShellEnvironmentScope, command_event_timeout, matches_hook_condition,
};
use serde_json::{Value, json};

use crate::mcp::elicitation;
use crate::sdk_hooks::{NOTIFICATION, SETUP};

mod command;
mod description;
mod http;
mod lifecycle;
mod mcp_tool;
mod model;
mod remote;
mod runtime;

use command::HookCommand;
pub(crate) use description::HookDescription;
use http::HttpHook;
pub(crate) use lifecycle::HookLifecycle;
use mcp_tool::McpHook;
use model::ModelHook;
pub(crate) use model::{ClientFactory, Workspace as ModelHookWorkspace};
use remote::{HookReply, RemoteHandler, RemoteHook};
pub(crate) use runtime::{HookRuntime, HookTiming};

#[derive(Clone, PartialEq)]
pub(crate) enum ConfiguredHook {
    Command(Arc<CommandHook>, HookCommand),
    Remote(Arc<RemoteHook>),
}

impl ConfiguredHook {
    #[cfg(test)]
    pub(crate) fn configured<'a>(
        group: &'a Value,
        event: &'a str,
        runtime: &'a HookRuntime,
        managed: bool,
        tool_conditions: bool,
    ) -> impl Iterator<Item = Self> + 'a {
        group["hooks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(move |value| {
                Self::from_config(value, event, runtime, managed, tool_conditions, false)
            })
    }

    fn from_config(
        value: &Value,
        event: &str,
        runtime: &HookRuntime,
        managed: bool,
        tool_conditions: bool,
        honor_once: bool,
    ) -> Option<Self> {
        let kind = value["type"].as_str()?;
        if event == SETUP && kind != "command"
            || matches!(
                event,
                NOTIFICATION | elicitation::EVENT | elicitation::RESULT
            ) && !matches!(kind, "command" | "http" | "mcp_tool")
            || !tool_conditions && value.get("if").is_some()
        {
            return None;
        }
        let once = (honor_once && value["once"] == true).then(HookOnce::default);
        let handler = match kind {
            "command" => {
                let hook = CommandHook::from_config(value)?
                    .with_once(once)
                    .with_peer_socket(runtime.peer_socket.clone())
                    .with_environment_exclusions(runtime.environment_exclusions());
                return Some(Self::Command(
                    Arc::new(hook),
                    HookCommand::new(runtime, event),
                ));
            }
            "http" => RemoteHandler::Http(HttpHook::parse(value, runtime.clone(), managed)?),
            "mcp_tool" => RemoteHandler::Mcp(McpHook::parse(value, runtime.mcp.clone(), managed)?),
            "prompt" | "agent" => RemoteHandler::Model(ModelHook::parse(
                value,
                event,
                runtime.model.clone(),
                managed,
            )?),
            _ => return None,
        };
        Some(Self::Remote(Arc::new(RemoteHook {
            handler,
            once,
            timings: runtime.timings.clone(),
        })))
    }

    pub(crate) fn once(&self) -> Option<&HookOnce> {
        match self {
            Self::Command(hook, _) => hook.once(),
            Self::Remote(hook) => hook.once.as_ref(),
        }
    }

    pub(crate) fn is_mcp_tool(&self) -> bool {
        matches!(self, Self::Remote(hook) if matches!(&hook.handler, RemoteHandler::Mcp(_)))
    }

    pub(crate) fn completed(&self) -> bool {
        self.once().is_some_and(HookOnce::completed)
    }

    pub(crate) fn with_plugin_options(
        self,
        root: &Path,
        project: &Path,
        options: Arc<BTreeMap<String, String>>,
    ) -> Self {
        match self {
            Self::Command(hook, command) => Self::Command(
                Arc::new(Arc::unwrap_or_clone(hook).with_plugin_options(root, project, options)),
                command,
            ),
            Self::Remote(mut hook) => {
                *Arc::make_mut(&mut hook).handler.plugin_mut() = Some(root.to_owned());
                Self::Remote(hook)
            }
        }
    }

    fn is_managed_remote(&self) -> bool {
        match self {
            Self::Command(..) => false,
            Self::Remote(hook) => hook.handler.managed(),
        }
    }

    fn same_handler(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Command(left, _), Self::Command(right, _)) => left.same_command(right),
            (Self::Remote(left), Self::Remote(right)) => {
                left.handler.same_definition(&right.handler)
            }
            _ => false,
        }
    }

    pub(crate) fn matches_tool_condition(
        &self,
        tool: &str,
        input: &Value,
        cwd: &Path,
        source: &Path,
    ) -> bool {
        match self {
            Self::Command(hook, _) => hook.matches_tool_condition(tool, input, cwd, source),
            Self::Remote(hook) => {
                matches_hook_condition(hook.handler.condition(), tool, input, cwd, source)
            }
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        if self.completed() {
            return false;
        }
        match self {
            Self::Command(..) => true,
            Self::Remote(hook) => hook.handler.enabled(),
        }
    }

    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Command(..) => "command",
            Self::Remote(hook) => hook.handler.kind(),
        }
    }

    pub(crate) fn blocks_on_failure(&self) -> bool {
        match self {
            Self::Command(hook, _) => hook.blocks_on_failure(),
            Self::Remote(hook) => hook.blocks_on_failure(),
        }
    }

    pub(crate) fn blocks_tool_on_error(&self, event: &str, error: &io::Error) -> bool {
        self.blocks_on_failure()
            || event == "PreToolUse"
                && error
                    .get_ref()
                    .is_some_and(|cause| cause.is::<noa_code_tools::mcp::MessageTooLarge>())
    }

    pub(crate) fn timeout(&self) -> Option<Duration> {
        match self {
            Self::Command(hook, _) => hook.timeout(),
            Self::Remote(hook) => hook.handler.timeout(),
        }
    }

    pub(crate) fn environment_file(
        &self,
        environment: &ShellEnvironment,
        scope: ShellEnvironmentScope,
    ) -> io::Result<Option<HookEnvironmentFile>> {
        match self {
            Self::Command(hook, _) => hook.environment_file(environment, scope),
            Self::Remote(_) => Ok(None),
        }
    }

    pub(crate) async fn command_event(
        &self,
        cwd: &Path,
        input: &[u8],
        event: &str,
        valid: impl FnOnce(&Value) -> bool,
    ) -> io::Result<Value> {
        match self {
            Self::Command(hook, command) if hook.runs_in_background() && event != NOTIFICATION => {
                Ok(command.spawn(hook, cwd, input, command_event_timeout(event), None))
            }
            Self::Command(hook, command) => {
                command
                    .observe(input, hook.command_event(cwd, input, event, valid))
                    .await
            }
            Self::Remote(hook) => {
                let reply = hook
                    .call(cwd, input, event, command_event_timeout(event), valid)
                    .await?;
                Ok(reply.into_value(event))
            }
        }
    }

    pub(crate) async fn task_event(&self, cwd: &Path, input: &[u8]) -> io::Result<Value> {
        match self {
            Self::Command(hook, command) if hook.runs_in_background() => {
                Ok(command.spawn(hook, cwd, input, Duration::from_secs(600), None))
            }
            Self::Command(hook, command) => {
                command.observe(input, hook.task_event(cwd, input)).await
            }
            Self::Remote(hook) => match hook.event(cwd, input, Duration::from_secs(600)).await {
                Err(error) if hook.blocks_on_failure() => {
                    Ok(json!({"decision":"block","reason":error.to_string()}))
                }
                answer => Ok(answer?.into_value("")),
            },
        }
    }

    pub(crate) async fn pre_compact(
        &self,
        cwd: &Path,
        input: &[u8],
    ) -> io::Result<Option<PreCompactOutput>> {
        match self {
            Self::Command(hook, command) if hook.runs_in_background() => {
                command.spawn(hook, cwd, input, Duration::from_secs(600), None);
                Ok(None)
            }
            Self::Command(hook, command) => {
                command.observe(input, hook.pre_compact(cwd, input)).await
            }
            Self::Remote(hook) => match hook.event(cwd, input, Duration::from_secs(600)).await {
                Ok(HookReply::Text(text)) => Ok((!text.is_empty())
                    .then(|| PreCompactOutput::Instructions(text.chars().take(10_000).collect()))),
                Ok(HookReply::Json(answer)) => Ok((answer["decision"] == "block").then(|| {
                    PreCompactOutput::Blocked(
                        answer["reason"]
                            .as_str()
                            .unwrap_or_default()
                            .chars()
                            .take(10_000)
                            .collect(),
                    )
                })),
                Ok(HookReply::Skipped) => Ok(None),
                Err(error) if hook.blocks_on_failure() => {
                    Ok(Some(PreCompactOutput::Blocked(error.to_string())))
                }
                Err(error) => Err(error),
            },
        }
    }

    pub(crate) async fn run(&self, cwd: &Path, input: &[u8]) -> io::Result<Option<String>> {
        self.run_with_default_timeout(cwd, input, Duration::from_secs(600))
            .await
    }

    pub(crate) async fn run_with_default_timeout(
        &self,
        cwd: &Path,
        input: &[u8],
        timeout: Duration,
    ) -> io::Result<Option<String>> {
        match self {
            Self::Command(hook, command) if hook.runs_in_background() => {
                command.spawn(hook, cwd, input, timeout, None);
                Ok(None)
            }
            Self::Command(hook, command) => {
                command
                    .observe(input, hook.run_with_default_timeout(cwd, input, timeout))
                    .await
            }
            Self::Remote(hook) => Ok(
                hook.event(cwd, input, timeout).await?.into_value("")["systemMessage"]
                    .as_str()
                    .map(str::to_owned),
            ),
        }
    }

    pub(crate) async fn session_start(
        &self,
        cwd: &Path,
        input: &[u8],
        environment: Option<HookEnvironmentFile>,
    ) -> io::Result<Value> {
        match self {
            Self::Command(hook, command) if command.startup_in_background(hook) => {
                Ok(command.spawn(hook, cwd, input, Duration::from_secs(600), environment))
            }
            Self::Command(hook, command) => {
                command
                    .observe(input, hook.session_start(cwd, input, environment))
                    .await
            }
            Self::Remote(hook) => Ok(hook
                .event(cwd, input, Duration::from_secs(600))
                .await?
                .into_value("SessionStart")),
        }
    }

    pub(crate) async fn directory_event(
        &self,
        cwd: &Path,
        input: &[u8],
        environment: Option<HookEnvironmentFile>,
    ) -> io::Result<Value> {
        match self {
            Self::Command(hook, command) if command.startup_in_background(hook) => {
                Ok(command.spawn(hook, cwd, input, Duration::from_secs(600), environment))
            }
            Self::Command(hook, command) => {
                command
                    .observe(input, hook.directory_event(cwd, input, environment))
                    .await
            }
            Self::Remote(hook) => Ok(hook
                .event(cwd, input, Duration::from_secs(600))
                .await?
                .into_value("")),
        }
    }

    pub(crate) async fn worktree_event(&self, cwd: &Path, input: &[u8]) -> io::Result<String> {
        match self {
            Self::Command(hook, command) => {
                command
                    .observe(input, hook.worktree_event(cwd, input))
                    .await
            }
            Self::Remote(hook) => match hook.event(cwd, input, Duration::from_secs(600)).await? {
                HookReply::Text(text) => Ok(text),
                HookReply::Skipped => Ok(String::new()),
                HookReply::Json(answer) => Ok(answer["hookSpecificOutput"]["worktreePath"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()),
            },
        }
    }
}

pub(crate) fn register_hook<T>(
    entries: &mut Vec<T>,
    hook: ConfiguredHook,
    matching_event: impl Fn(&T) -> Option<&ConfiguredHook>,
    entry: impl FnOnce(ConfiguredHook) -> T,
) {
    if let Some((index, previous)) = entries.iter().enumerate().find_map(|(index, item)| {
        let previous = matching_event(item)?;
        previous.same_handler(&hook).then_some((index, previous))
    }) {
        if previous.is_managed_remote() && !hook.is_managed_remote() {
            return;
        }
        entries.remove(index);
    }
    entries.push(entry(hook));
}
