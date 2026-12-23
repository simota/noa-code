use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use futures_util::future::BoxFuture;
use noa_code_core::{Message, ModelError, StopReason, ToolOutput, ToolSpec};
use serde_json::Value;

use crate::{Failure, GoalEvaluation, Interrupt};

pub struct ToolInvocation<'a> {
    pub id: &'a str,
    pub spec: &'a ToolSpec,
    pub input: &'a Value,
    pub batch_size: usize,
}

#[derive(Default)]
pub struct ToolPreparation {
    pub input: Option<Value>,
    pub rejection: Option<String>,
    pub approved: bool,
    pub host_approved: bool,
    pub review_after_hook: bool,
    pub permission_updates: Vec<Value>,
    pub deferred: bool,
    pub stop_after: Option<String>,
    pub context: Vec<String>,
    pub notices: Vec<Value>,
    pub permission_comments: Vec<PermissionComment>,
    pub interrupt_turn: bool,
}

#[derive(Default)]
pub struct ToolFeedback {
    pub replacement: Option<String>,
    pub classifier_context: Option<ClassifierContextNote>,
    pub context: Vec<String>,
    pub notices: Vec<Value>,
    pub stop_after: Option<String>,
}

pub const MAX_CLASSIFIER_CONTEXT_CHARS: usize = 2_000;

#[derive(Clone)]
pub struct ClassifierContextNote {
    pub text: String,
    pub live_sdk: bool,
}

pub type ClassifierContexts = BTreeMap<(usize, usize), ClassifierContextNote>;

pub struct ToolResultContext<'a> {
    pub tool_use_id: &'a str,
    pub note: &'a ClassifierContextNote,
}

pub struct BatchToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
}

#[derive(Default)]
pub struct HookFeedback {
    pub context: Vec<String>,
    pub end_context: Vec<String>,
    pub notices: Vec<Value>,
    pub stop_after: Option<String>,
    pub goal_evaluation: Option<GoalEvaluation>,
}

pub type ToolBatchFeedback = HookFeedback;

#[derive(Clone, Copy)]
pub struct StopCheck<'a> {
    pub last_assistant_message: &'a str,
    pub messages: &'a [Message],
    pub active: bool,
    pub consecutive: usize,
}

pub enum StopFailure<'a> {
    Request(&'a Failure),
    ContextLimit,
    MaxTokens,
}

pub type ToolRun<'a> = BoxFuture<'a, (ToolOutput, Option<PathBuf>)>;
pub type InterceptedToolRun<'a> = BoxFuture<'a, (ToolOutput, Option<PathBuf>, ToolRunMetadata)>;
pub type ToolRunObserver = for<'a> fn(InterceptedToolRun<'a>) -> InterceptedToolRun<'a>;

#[derive(Default)]
pub struct ToolRunMetadata {
    pub updated_input: Option<Value>,
    pub permission_duration: Duration,
    pub permission_comments: Vec<PermissionComment>,
    pub interrupt_turn: bool,
}

pub enum PermissionComment {
    Approved(String),
    Denied(String),
}

pub type HookResponse<'a> = BoxFuture<'a, HookFeedback>;
pub const TOOL_HOOK_STOPPED: &str = "stopped by tool hook";
pub const TOOL_DEFERRED: &str = "tool_deferred";
pub const TOOL_DEFERRED_UNAVAILABLE: &str = "tool_deferred_unavailable";
pub(crate) const DEFERRED_TOOL_SKIPPED: &str = "Deferred tool call was skipped.";

pub fn is_deferred(stop: &StopReason) -> bool {
    matches!(stop, StopReason::Other(reason) if matches!(reason.as_str(), TOOL_DEFERRED | TOOL_DEFERRED_UNAVAILABLE))
}

pub trait ToolInterceptor: Send + Sync {
    fn take_context_compaction_request(&self) -> bool {
        false
    }

    fn check_tool_batch(&self) -> Result<(), ModelError> {
        Ok(())
    }

    fn prepare<'a>(
        &'a self,
        call: ToolInvocation<'a>,
        interrupt: Option<&'a Interrupt>,
    ) -> BoxFuture<'a, ToolPreparation>;

    fn complete<'a>(
        &'a self,
        call: ToolInvocation<'a>,
        output: &'a ToolOutput,
        elapsed: Duration,
        interrupt: Option<&'a Interrupt>,
    ) -> BoxFuture<'a, ToolFeedback>;

    fn rejection_notice(
        &self,
        _id: &str,
        _tool: &str,
        _input: &Value,
        _reason: &str,
    ) -> Option<Value> {
        None
    }

    fn has_batch_hook(&self) -> bool {
        false
    }

    fn complete_batch<'a>(
        &'a self,
        _calls: &'a [BatchToolCall],
        _results: &'a Message,
        _interrupt: Option<&'a Interrupt>,
    ) -> BoxFuture<'a, HookFeedback> {
        Box::pin(async { HookFeedback::default() })
    }

    fn run<'a>(
        &'a self,
        _call: ToolInvocation<'a>,
        _preparation: &'a ToolPreparation,
        _interrupt: Option<&'a Interrupt>,
        run: ToolRun<'a>,
    ) -> InterceptedToolRun<'a> {
        Box::pin(async move {
            let (output, path) = run.await;
            (output, path, ToolRunMetadata::default())
        })
    }
}
