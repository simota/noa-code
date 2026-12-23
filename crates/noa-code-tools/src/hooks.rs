use std::future::Future;
use std::path::Path;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

mod bash_scope;
mod capture;
mod command;
mod condition;
mod environment;
mod events;
mod once;
mod process;
mod shell_output;
mod start_output;
#[cfg(test)]
mod tests;
mod trace;

pub use bash_scope::{
    BackgroundBashRunner, BashActivity, BashObserver, BashRun, bash_observer,
    with_background_bash_runner, with_bash_activity, with_bash_observer,
    with_bash_permission_denials, with_git_ref_trace,
};
pub(crate) use bash_scope::{
    background_bash_runner, git_ref_trace, observe_bash, observe_bash_permission_denial,
    record_bash_activity,
};
pub use capture::CommandCapture;
pub use command::CommandHook;
pub(crate) use condition::shell::{RestrictedShell, command_text_matches};
pub use condition::shell::{
    ShellAndLists, ShellStatement, literal_command, shell_and_lists, shell_calls,
};
pub use environment::{
    HookEnvironmentFile, PeerSocket, PeerSocketEnvironment, SHELL_ENV_FILE, SessionIdEnvironment,
    ShellEnvironment, ShellEnvironmentScope,
};
pub use events::{AsyncCommandOutput, PreCompactOutput};
pub use once::HookOnce;
pub(crate) use shell_output::shell_output;
pub use shell_output::{
    ShellDirectory, ShellOutput, shell_directory, with_shell_directory, with_shell_output,
};
pub use start_output::{HookOutputError, validate_session_start_output};
pub use trace::{
    PropagatedTrace, active_trace_context, apply_trace_context, strip_otel_env, with_trace_context,
};

pub fn matches_hook_condition(
    rule: Option<&str>,
    tool: &str,
    input: &Value,
    cwd: &Path,
    source: &Path,
) -> bool {
    rule.is_none_or(|rule| condition::matches(rule, tool, input, cwd, source))
}

tokio::task_local! {
    static APPROVED_TOOL: Option<String>;
}

pub async fn with_tool_approval<T>(name: String, work: impl Future<Output = T>) -> T {
    APPROVED_TOOL.scope(Some(name), work).await
}

pub async fn without_tool_approval<T>(work: impl Future<Output = T>) -> T {
    APPROVED_TOOL.scope(None, work).await
}

pub(crate) fn tool_approved(name: &str) -> bool {
    APPROVED_TOOL
        .try_with(|approved| approved.as_deref() == Some(name))
        .unwrap_or_default()
}

pub fn command_event_timeout(event: &str) -> Duration {
    Duration::from_secs(match event {
        "MessageDisplay" => 10,
        "UserPromptSubmit" | "PreModelSwitch" | "PostModelSwitch" => 30,
        _ => 600,
    })
}

pub fn matches_event(pattern: &str, value: &str) -> bool {
    if matches!(pattern, "" | "*") {
        return true;
    }
    if pattern
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"_- ,|".contains(&byte))
    {
        return pattern.split(['|', ',']).any(|entry| entry.trim() == value);
    }
    Regex::new(pattern).is_ok_and(|regex| regex.is_match(value))
}

pub fn valid_tool_input(schema: &Value, input: &Value) -> bool {
    jsonschema::validator_for(schema).is_ok_and(|validator| validator.is_valid(input))
}

pub fn matches_error_event(pattern: &str, value: &str) -> bool {
    if matches!(pattern, "" | "*") {
        return true;
    }
    if pattern
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"_|".contains(&byte))
    {
        return pattern.split('|').any(|entry| entry == value);
    }
    Regex::new(pattern).is_ok_and(|regex| regex.is_match(value))
}
