use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noa_code_agent::Interrupt;
use noa_code_tools::hooks::ShellEnvironmentScope;
use serde_json::{Value, json};
use tokio::task::JoinSet;

use super::callback::{Answer, invoke_callbacks};
use super::concurrent::{join_in_order, until_interrupted};
use super::directory::{merge_watch_paths, run_directory_commands};
use super::output::{event, hook_context, nonempty_string};
use super::registration::Hooks;
use super::{SESSION_END, SESSION_START, SETUP};
use crate::managed_sessions::random_session_id;
use crate::mcp::sdk::Host;
use crate::settings::DirectorySettings;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartSource {
    Startup,
    Resume,
    Fork,
    Clear,
    Compact,
}

impl StartSource {
    pub(crate) const ALL: [Self; 5] = [
        Self::Startup,
        Self::Resume,
        Self::Fork,
        Self::Clear,
        Self::Compact,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::Resume => "resume",
            Self::Fork => "fork",
            Self::Clear => "clear",
            Self::Compact => "compact",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EndReason {
    Clear,
    Resume,
    PromptInputExit,
    Other,
}

impl EndReason {
    pub(crate) const ALL: [Self; 4] = [
        Self::Clear,
        Self::Resume,
        Self::PromptInputExit,
        Self::Other,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Clear => "clear",
            Self::Resume => "resume",
            Self::PromptInputExit => "prompt_input_exit",
            Self::Other => "other",
        }
    }
}

pub(crate) fn session_end_timeout_override() -> Option<Duration> {
    std::env::var("CLAUDE_CODE_SESSIONEND_HOOKS_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
}

#[derive(Default)]
pub(crate) struct StartFeedback {
    pub context: Vec<String>,
    pub notices: Vec<Value>,
    pub initial_message: Option<String>,
    pub title: Option<String>,
    pub reload_skills: bool,
    watch_paths: Option<BTreeSet<PathBuf>>,
}

impl StartFeedback {
    fn apply(&mut self, output: &Value, source: StartSource) {
        if output["async"] == true {
            return;
        }
        let specific = &output["hookSpecificOutput"];
        if let Some(context) = nonempty_string(&specific["additionalContext"]) {
            self.context
                .push(hook_context("SessionStart hook context", context));
        }
        if let Some(message) = nonempty_string(&output["systemMessage"]) {
            self.notices
                .push(event("notice", format!("{SESSION_START} says: {message}")));
        }
        if !matches!(source, StartSource::Clear | StartSource::Compact)
            && let Some(title) = nonempty_string(&specific["sessionTitle"])
        {
            self.title = Some(title.to_owned());
        }
        if source != StartSource::Compact && self.initial_message.is_none() {
            self.initial_message =
                nonempty_string(&specific["initialUserMessage"]).map(str::to_owned);
        }
        self.reload_skills |= specific["reloadSkills"] == true;
        merge_watch_paths(&mut self.watch_paths, output, SESSION_START);
    }
}

pub(crate) async fn setup(directories: &DirectorySettings, cwd: &Path, trigger: &str) {
    let commands: Vec<_> = directories
        .turn_hooks(SETUP, trigger)
        .map(|hook| {
            let environment = hook.environment_file(
                &directories.shell_environment,
                ShellEnvironmentScope::Session,
            );
            (hook, environment)
        })
        .collect();
    if commands.is_empty() {
        return;
    }
    let mut input = directories.start_input(cwd);
    input["hook_event_name"] = json!(SETUP);
    input["trigger"] = json!(trigger);
    run_directory_commands(commands, cwd, &input).await;
}

pub(crate) async fn start_session(
    directories: &DirectorySettings,
    cwd: &Path,
    mut input: Value,
    source: StartSource,
    sdk: Option<(&Hooks, &Host)>,
    interrupt: Option<&Interrupt>,
) -> StartFeedback {
    if interrupt.is_some_and(Interrupt::requested) {
        return StartFeedback::default();
    }
    input["hook_event_name"] = json!(SESSION_START);
    input["source"] = json!(source.name());
    if source == StartSource::Clear {
        input.as_object_mut().expect("hook input").remove("model");
    }
    let shell_directory = directories.shell_directory();
    let cwd = shell_directory.as_deref().unwrap_or(cwd);
    input["cwd"] = json!(cwd.to_string_lossy());
    directories.configure_file_watches(cwd, &input, sdk, None);
    let callbacks = async {
        if let Some((hooks, host)) = sdk {
            hooks
                .session_start(host.clone(), &input, source, interrupt)
                .await
        } else {
            StartFeedback::default()
        }
    };
    let commands = async {
        let work = run_start_commands(directories, cwd, &input, source);
        until_interrupted(interrupt, work).await.unwrap_or_default()
    };
    let (mut commands, callbacks) = tokio::join!(commands, callbacks);
    commands.context.extend(callbacks.context);
    commands.notices.extend(callbacks.notices);
    commands.title = callbacks.title.or(commands.title);
    commands.initial_message = commands.initial_message.or(callbacks.initial_message);
    commands.reload_skills |= callbacks.reload_skills;
    if let Some(paths) = callbacks.watch_paths {
        commands
            .watch_paths
            .get_or_insert_with(BTreeSet::new)
            .extend(paths);
    }
    if let Some(paths) = commands.watch_paths.take() {
        directories.configure_file_watches(cwd, &input, sdk, Some(paths));
    }
    commands
}

async fn run_start_commands(
    directories: &DirectorySettings,
    cwd: &Path,
    input: &Value,
    source: StartSource,
) -> StartFeedback {
    let mut commands = directories.start_hooks(source).peekable();
    if commands.peek().is_none() {
        return StartFeedback::default();
    }
    let input = Arc::<str>::from(format!("{input}\n"));
    let mut pending = JoinSet::new();
    for (index, command) in commands.enumerate() {
        let cwd = cwd.to_owned();
        let input = input.clone();
        let environment = command.environment_file(
            &directories.shell_environment,
            ShellEnvironmentScope::Session,
        );
        pending.spawn(async move {
            let output = match environment {
                Ok(environment) => {
                    command
                        .session_start(&cwd, input.as_bytes(), environment)
                        .await
                }
                Err(error) => Err(error),
            };
            (index, output)
        });
    }
    let mut feedback = StartFeedback::default();
    for result in join_in_order(pending).await {
        match result {
            Ok(output) => feedback.apply(&output, source),
            Err(error) => feedback.notices.push(event(
                "warning",
                format!("{SESSION_START} hook failed: {error}"),
            )),
        }
    }
    feedback
}

impl Hooks {
    pub(crate) async fn session_end(
        &self,
        host: Host,
        mut input: Value,
        reason: EndReason,
        budget: Duration,
        interrupt: &Interrupt,
    ) {
        let (Ok(prompt_id), Ok(tool_use_id)) = (random_session_id(), random_session_id()) else {
            return;
        };
        input["hook_event_name"] = json!(SESSION_END);
        input["reason"] = json!(reason.name());
        input["prompt_id"] = json!(prompt_id);
        let callbacks = self
            .session_end
            .iter()
            .filter(|callback| callback.matches(reason.name()));
        let work = invoke_callbacks(
            callbacks,
            &host,
            &input,
            Some(&tool_use_id),
            Some(interrupt),
        );
        tokio::pin!(work);
        tokio::select! {
            _ = &mut work => (),
            () = tokio::time::sleep(budget) => {
                interrupt.request();
                let _ = work.await;
            },
        }
    }

    pub(super) async fn session_start(
        &self,
        host: Host,
        input: &Value,
        source: StartSource,
        interrupt: Option<&Interrupt>,
    ) -> StartFeedback {
        let callbacks: Vec<_> = self
            .session_start
            .iter()
            .filter(|callback| callback.matches(source.name()))
            .collect();
        let mut feedback = StartFeedback::default();
        let Ok(Some(answers)) =
            invoke_callbacks(callbacks.into_iter(), &host, input, None, interrupt).await
        else {
            return feedback;
        };
        for (callback, answer) in answers {
            match answer {
                Answer::Output(output) => feedback.apply(&output, source),
                Answer::Failed => feedback.notices.push(callback.failure(SESSION_START).0),
                Answer::TimedOut => feedback.notices.push(event(
                    "warning",
                    format!(
                        "{SESSION_START} hook callback timed out after {}ms",
                        callback.timeout.as_millis()
                    ),
                )),
            }
        }
        feedback
    }
}
