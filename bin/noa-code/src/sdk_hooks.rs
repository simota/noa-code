use std::future::Future;
use std::time::Duration;

use serde_json::{Value, json};

mod auto_review;
mod callback;
mod compaction;
mod complete;
mod concurrent;
mod directory;
mod elicitation_callbacks;
mod interceptor;
mod message_display;
mod model_switch;
mod observers;
mod output;
mod permission;
mod permission_hook;
mod plan_review;
mod prepare;
mod prompt;
mod registration;
mod session;
mod skill_shell;
mod stop_failure;
mod subagent;
mod task_callbacks;
mod terminal_approval;
mod tool_dispatch;
mod tool_hooks;
mod tool_input;
mod tool_run;
mod turn;

pub(crate) use compaction::{
    CompactEvent, CompactFeedback, CompactSdk, CompactTrigger, CompactionHooks,
};
pub(crate) use directory::{
    MainShell, PreparedDirectoryHook, merge_watch_paths, run_directory_commands,
};
pub(crate) use elicitation_callbacks::ElicitationCallbacks;
pub(crate) use model_switch::ModelSwitchCallbacks;
pub(crate) use output::{configured_hook_output, hook_context, valid_output, valid_specific_event};
pub(crate) use prompt::{Check, PromptChecks, Stop, interrupted_prompt};
pub(crate) use registration::Hooks;
pub(crate) use session::{
    EndReason, StartFeedback, StartSource, session_end_timeout_override, setup, start_session,
};
pub(crate) use stop_failure::{failure_kind, stop_failure};
pub(crate) use task_callbacks::TaskCallbacks;
pub(crate) use tool_hooks::{ToolHooks, ToolSession};
pub(crate) use tool_input::{deferred_call_payload, deferred_tool_use};
pub(crate) use turn::before_stop;

pub(crate) const PROMPT: &str = "UserPromptSubmit";
pub(crate) const PROMPT_EXPANSION: &str = "UserPromptExpansion";
pub(crate) const MESSAGE_DISPLAY: &str = "MessageDisplay";
pub(crate) const NOTIFICATION: &str = "Notification";
pub(crate) const CONFIG_CHANGE: &str = "ConfigChange";
pub(crate) const SETUP: &str = "Setup";
pub(crate) const SESSION_START: &str = "SessionStart";
pub(crate) const INSTRUCTIONS_LOADED: &str = "InstructionsLoaded";
pub(crate) const CWD_CHANGED: &str = "CwdChanged";
pub(crate) const FILE_CHANGED: &str = "FileChanged";
pub(crate) const DIRECTORY_ADDED: &str = "DirectoryAdded";
pub(crate) const SESSION_END: &str = "SessionEnd";
pub(crate) const SESSION_END_TIMEOUT: Duration = Duration::from_millis(1500);

pub(crate) fn instruction_loaded_input(
    mut common: Value,
    permission: &str,
    load: &noa_code_core::instruction_markdown::InstructionLoad,
) -> Value {
    use noa_code_core::instruction_markdown::InstructionReason;

    common["hook_event_name"] = json!(INSTRUCTIONS_LOADED);
    common["permission_mode"] = json!(permission);
    common["file_path"] = json!(load.file.to_string_lossy());
    common["memory_type"] = json!(load.memory.name());
    common["load_reason"] = json!(load.reason.name());
    if let Some(trigger) = &load.trigger {
        common["trigger_file_path"] = json!(trigger.to_string_lossy());
    }
    match &load.reason {
        InstructionReason::PathGlobMatch(globs) => common["globs"] = json!(globs),
        InstructionReason::Include(parent) => {
            common["parent_file_path"] = json!(parent.to_string_lossy())
        }
        _ => {}
    }
    common
}

const PRE_COMPACT: &str = "PreCompact";
const POST_COMPACT: &str = "PostCompact";
const PRE_TOOL: &str = "PreToolUse";
const SKILL_SHELL: &str = "PreSkillShellCommand";
const PERMISSION_REQUEST: &str = "PermissionRequest";
const PERMISSION_DENIED: &str = "PermissionDenied";
const POST_TOOL: &str = "PostToolUse";
const TOOL_FAILURE: &str = "PostToolUseFailure";
pub(crate) const POST_BATCH: &str = "PostToolBatch";
pub(crate) const STOP: &str = "Stop";
pub(crate) const STOP_FAILURE: &str = "StopFailure";
pub(crate) const SUBAGENT_START: &str = "SubagentStart";
pub(crate) const SUBAGENT_STOP: &str = "SubagentStop";
pub(crate) const TEAMMATE_IDLE: &str = "TeammateIdle";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolEvent {
    Before,
    Success,
    Failure,
    Permission,
    Denied,
    SkillShell,
}

impl ToolEvent {
    pub(crate) const ALL: [Self; 6] = [
        Self::Before,
        Self::Success,
        Self::Failure,
        Self::Permission,
        Self::Denied,
        Self::SkillShell,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Before => PRE_TOOL,
            Self::Success => POST_TOOL,
            Self::Failure => TOOL_FAILURE,
            Self::Permission => PERMISSION_REQUEST,
            Self::Denied => PERMISSION_DENIED,
            Self::SkillShell => SKILL_SHELL,
        }
    }
}

tokio::task_local! {
    static ACTIVE_TOOL_HOOKS: Option<ToolHooks>;
    static TASK_CALLBACKS: TaskCallbacks;
}

pub(crate) fn active_tool_hooks() -> Option<ToolHooks> {
    ACTIVE_TOOL_HOOKS.try_with(Clone::clone).ok().flatten()
}

pub(crate) fn task_callbacks() -> Option<TaskCallbacks> {
    TASK_CALLBACKS.try_with(Clone::clone).ok()
}

pub(crate) async fn with_tool_hooks<T>(
    hooks: Option<ToolHooks>,
    work: impl Future<Output = T>,
) -> T {
    ACTIVE_TOOL_HOOKS.scope(hooks, work).await
}

#[cfg(test)]
pub(crate) use tests::configured_tool_hooks;

#[cfg(test)]
mod tests;
