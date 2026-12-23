use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use noa_code_core::{
    Block, Message, ModelClient, ModelError, Request, StopReason, TokenUsage, Tool, ToolOutput,
    ToolSearchCatalog, ToolSpec,
};
use serde_json::Value;

use crate::{
    ForkParent, GoalEvaluation, HookFeedback, HookResponse, Interrupt, MessageLog, QueuedInput,
    RecordedUsage, RequestExtensions, RequestModels, StopCheck, StopFailure, ToolInterceptor,
    ToolResultContext, ToolRunObserver, TurnDriver,
};

pub type ToolResolution<'a> = BoxFuture<'a, Option<Box<dyn Tool>>>;

pub type StartHookOutputs = BTreeMap<u64, u64>;

pub struct ModelContext {
    pub text: Vec<String>,
    pub start_hook_outputs: Option<Arc<StartHookOutputs>>,
}

impl From<Vec<String>> for ModelContext {
    fn from(text: Vec<String>) -> Self {
        Self {
            text,
            start_hook_outputs: None,
        }
    }
}

pub trait Observer: Send {
    fn on_text(&mut self, text: &str);
    fn on_server_tool(&mut self, _model: Option<&str>, _block: &Value) {}
    fn streams_display_batches(&self) -> bool {
        false
    }
    fn on_stream_text<'a>(&'a mut self, text: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.on_text(text) })
    }
    fn on_tool_call(&mut self, name: &str, input: &Value);
    fn on_tool_result(&mut self, name: &str, output: &ToolOutput);
    fn on_tool_result_with_id(&mut self, _: &str, name: &str, output: &ToolOutput) {
        self.on_tool_result(name, output);
    }
    fn tool_run_observer(&self) -> Option<ToolRunObserver> {
        None
    }
    fn finish_after_tool_batch(&self) -> Option<&'static str> {
        None
    }
    fn on_model_request(&mut self) {}
    fn prepare_system_prompt(&mut self, _: Option<&mut dyn MessageLog>) -> Result<(), ModelError> {
        Ok(())
    }
    fn checkpoint_tool_state(&self, _: &str, _: &mut dyn MessageLog) -> std::io::Result<()> {
        Ok(())
    }
    fn budget_exhausted(&self) -> bool {
        false
    }
    fn on_request_context(
        &mut self,
        _: &Request<'_>,
        _: &[usize],
        _: bool,
        _: &[ToolResultContext<'_>],
    ) {
    }
    fn on_request_context_with_tool_search(
        &mut self,
        request: &Request<'_>,
        _: Option<ToolSearchCatalog<'_>>,
        summary_indices: &[usize],
        can_compact: bool,
        tool_result_contexts: &[ToolResultContext<'_>],
    ) {
        self.on_request_context(request, summary_indices, can_compact, tool_result_contexts);
    }
    fn request_models(&self) -> Option<Arc<RequestModels>> {
        None
    }
    fn prepare_prompt_suggestion(
        &mut self,
        _: (&str, &dyn ModelClient),
        _: &Request<'_>,
        _: Option<ToolSearchCatalog<'_>>,
        _: &[Block],
    ) {
    }
    fn request_tools(&self) -> Vec<Box<dyn Tool>> {
        Vec::new()
    }
    fn capture_fork_parent(&self) -> bool {
        false
    }
    fn set_fork_parent(&mut self, _: Option<Arc<ForkParent>>) {}
    fn resolve_missing_tool<'a>(&self, _: &'a str, _: bool) -> Option<ToolResolution<'a>> {
        None
    }
    fn tool_interceptor(&self) -> Option<&dyn ToolInterceptor> {
        None
    }
    fn turn_driver(&mut self) -> Option<&mut dyn TurnDriver> {
        None
    }
    fn drop_unavailable_deferred_tool(&self) -> bool {
        false
    }

    fn skip_deferred_tool_resume(&self) -> bool {
        false
    }
    fn on_deferred_tool_dropped(&mut self, _: &Block, _: &Path) -> std::io::Result<()> {
        Ok(())
    }
    fn before_stop<'a>(&'a self, _: StopCheck<'a>, _: Option<&'a Interrupt>) -> HookResponse<'a> {
        Box::pin(async { HookFeedback::default() })
    }
    fn before_stop_with_log<'a>(
        &'a mut self,
        check: StopCheck<'a>,
        interrupt: Option<&'a Interrupt>,
        _: Option<&'a mut dyn MessageLog>,
    ) -> BoxFuture<'a, std::io::Result<HookFeedback>> {
        Box::pin(async move { Ok(self.before_stop(check, interrupt).await) })
    }
    fn on_stop_failure<'a>(
        &'a mut self,
        _: StopFailure<'a>,
        _: Option<&'a Interrupt>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    fn on_tool_notice(&mut self, _: Value) {}
    fn on_goal_evaluation(&mut self, _: &GoalEvaluation) {}
    fn on_primary_model(&mut self, _: &str) {}
    fn on_model_attempt(&mut self, _: Duration) {}
    fn on_model_fallback(&mut self, _: &str, _: &str) {}
    fn on_model_access_fallback(&mut self, from: &str, to: &str) {
        self.on_model_fallback(from, to);
    }
    fn switch_on_refusal(&mut self, _: &str, _: &str) -> bool {
        false
    }
    fn on_user_input(&mut self, _: &Message) {}
    fn on_message(&mut self, _: &Message, _: Option<&StopReason>) {}
    fn on_assistant_message<'a>(
        &'a mut self,
        message: &'a Message,
        stop: &'a StopReason,
        _: Option<&'a Interrupt>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.on_message(message, Some(stop)) })
    }
    fn handles_auto_compaction(&self) -> bool {
        false
    }
    fn before_auto_compaction<'a>(
        &'a mut self,
        _: Option<&'a Interrupt>,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { Some(String::new()) })
    }
    fn on_auto_compaction(&mut self, _: Option<u64>) {}
    fn after_auto_compaction<'a>(
        &'a mut self,
        _: &'a str,
        _: Option<&'a Interrupt>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    fn after_auto_compaction_with_log<'a>(
        &'a mut self,
        summary: &'a str,
        interrupt: Option<&'a Interrupt>,
        _: Option<&'a mut dyn MessageLog>,
    ) -> BoxFuture<'a, ()> {
        self.after_auto_compaction(summary, interrupt)
    }
    fn take_model_context(&mut self) -> Vec<String> {
        Vec::new()
    }
    fn take_model_context_with_log(&mut self, _: Option<&dyn MessageLog>) -> ModelContext {
        self.take_model_context().into()
    }
    fn git_status_snapshot<'a>(&'a mut self, _: &'a Path) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }
    fn running_background_task_context(&self) -> Option<String> {
        None
    }
    fn before_model_request_context(&mut self) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async { Vec::new() })
    }
    fn before_model_request_context_with_log<'a>(
        &'a mut self,
        _: usize,
        _: Option<&'a mut dyn MessageLog>,
    ) -> BoxFuture<'a, std::io::Result<Vec<String>>> {
        Box::pin(async { Ok(self.before_model_request_context().await) })
    }
    fn project_request_messages<'a>(
        &self,
        messages: Cow<'a, [Message]>,
        _: &[ToolSpec],
        _: Option<ToolSearchCatalog<'_>>,
    ) -> Cow<'a, [Message]> {
        messages
    }
    fn take_background_notifications(&mut self) -> Vec<String> {
        Vec::new()
    }
    fn before_background_notifications_recorded(
        &mut self,
        _: &Message,
        _: &dyn MessageLog,
    ) -> std::io::Result<()> {
        Ok(())
    }
    fn background_notifications_recorded(&mut self, _: &Message) {}
    fn take_queued_message(&mut self) -> Option<String> {
        None
    }
    fn take_queued_input(&mut self, _cwd: &std::path::Path) -> Option<QueuedInput> {
        self.take_queued_message().map(QueuedInput::plain)
    }
    fn on_queued_message(&mut self, message: &Message) {
        self.on_user_input(message);
    }
    fn on_final_answer(&mut self, _: Value) {}
    fn on_cache_read(&mut self, _: u64) {}
    fn on_usage(&mut self, _: &TokenUsage) {}
    fn request_extensions(
        &self,
        _: &Request<'_>,
        _: &BTreeSet<String>,
    ) -> Option<RequestExtensions> {
        None
    }
    fn record_request_usage(&mut self, _: &RecordedUsage) -> std::io::Result<()> {
        Ok(())
    }
    fn on_retry(&mut self, _error: &ModelError, _delay: Duration, _attempt: u32, _attempts: u32) {}
    fn interrupt(&self) -> Option<Interrupt> {
        None
    }

    fn pause_at_model_request(&self) -> Option<Interrupt> {
        None
    }
}
