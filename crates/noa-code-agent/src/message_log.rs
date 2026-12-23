use std::collections::BTreeSet;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, atomic::Ordering};

use noa_code_core::{
    Message, Request, StopReason, TokenUsage, ToolOutput, ToolSearchCatalog, ToolSpec,
};
use serde_json::Value;

use crate::{
    ClassifierContextNote, ClassifierContexts, ContextCompaction, GoalEvaluation,
    SessionLogPosition, StartHookOutputs, TaskInput, end_conversation,
};

#[derive(Clone, Copy)]
pub struct AutoCompactionBoundary {
    pub pre_tokens: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordedUsage {
    pub model: Option<String>,
    pub tokens: TokenUsage,
    pub api_duration_ms: Option<u64>,
    pub activity: Option<RequestActivity>,
    pub effort: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestActivity {
    pub id: String,
    pub unix_seconds: u64,
    pub mcp_servers: Option<BTreeSet<String>>,
    pub cache_inputs: Option<PromptCacheInputs>,
    pub extensions: Option<Box<RequestExtensions>>,
}

impl RequestActivity {
    pub(crate) fn now(
        mcp_servers: BTreeSet<String>,
        cache_inputs: Option<PromptCacheInputs>,
        extensions: Option<Box<RequestExtensions>>,
    ) -> Self {
        use std::hash::{BuildHasher, RandomState};
        use std::sync::OnceLock;
        use std::sync::atomic::AtomicU64;
        use std::time::{SystemTime, UNIX_EPOCH};

        static RUN: OnceLock<u64> = OnceLock::new();
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let run = RUN.get_or_init(|| RandomState::new().hash_one(std::process::id()));
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        Self {
            id: format!("{run:016x}{sequence:016x}"),
            unix_seconds: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            mcp_servers: Some(mcp_servers),
            cache_inputs,
            extensions,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestExtensions {
    pub skills: BTreeSet<String>,
    pub subagent: Option<String>,
    pub plugins: BTreeSet<String>,
    pub scheduled_run: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PromptCacheInputs {
    pub scope: u64,
    pub tools: u64,
    pub system: u64,
}

impl PromptCacheInputs {
    pub(crate) fn capture(request: &Request<'_>, catalog: Option<ToolSearchCatalog<'_>>) -> Self {
        use std::hash::{BuildHasher, Hash, Hasher, RandomState};
        use std::sync::OnceLock;

        static DIGEST_KEY: OnceLock<RandomState> = OnceLock::new();
        let key = DIGEST_KEY.get_or_init(RandomState::new);
        let mut tools = key.build_hasher();
        let mut hash_tools = |specs: &[ToolSpec]| {
            specs.len().hash(&mut tools);
            let mut ordered: Vec<_> = specs.iter().collect();
            ordered.sort_by(|left, right| left.name.cmp(&right.name));
            for spec in ordered {
                (&spec.name, &spec.description, &spec.input_schema).hash(&mut tools);
            }
        };
        hash_tools(request.tools);
        if let Some(catalog) = catalog {
            hash_tools(catalog.definitions);
            catalog.search_name.hash(&mut tools);
        }
        Self {
            scope: key.hash_one(std::process::id()),
            tools: tools.finish(),
            system: key.hash_one(request.system),
        }
    }
}

pub trait MessageLog: Send {
    fn recorded_task_inputs(&self) -> &[Option<TaskInput>] {
        &[]
    }

    fn tool_result_directory(&self) -> Option<PathBuf> {
        None
    }

    fn record_mcp_skill_manifests(&mut self, _: Vec<Value>) -> std::io::Result<()> {
        Ok(())
    }

    fn clear_goal(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "this session log cannot store a goal",
        ))
    }

    fn record_goal_evaluation(&mut self, _: usize, _: &GoalEvaluation) -> std::io::Result<()> {
        Ok(())
    }

    fn record_peer_idle_notice(&mut self, _: usize, _: &str) -> std::io::Result<()> {
        Ok(())
    }

    fn budget_exceeded(&mut self) -> std::io::Result<()> {
        Ok(())
    }
    fn append(&mut self, message: &Message, stop: Option<&StopReason>) -> std::io::Result<()>;

    fn start_hook_outputs(&self) -> Option<&StartHookOutputs> {
        None
    }

    fn append_with_start_hook_outputs(
        &mut self,
        message: &Message,
        stop: Option<&StopReason>,
        _outputs: Arc<StartHookOutputs>,
    ) -> std::io::Result<()> {
        self.append(message, stop)
    }

    fn append_queued_input(&mut self, message: &Message, _text: String) -> std::io::Result<()> {
        self.append(message, None)
    }

    fn append_background_notification(&mut self, message: &Message) -> std::io::Result<()> {
        self.append_turn_context(message)
    }

    fn session_log_position(&self) -> std::io::Result<Option<SessionLogPosition>> {
        Ok(None)
    }

    fn append_turn_context(&mut self, message: &Message) -> std::io::Result<()> {
        self.append(message, None)
    }

    fn pause_turn(&mut self, _remaining_model_requests: usize) -> std::io::Result<()> {
        Ok(())
    }

    fn pause_turn_after_tools(&mut self, remaining_model_requests: usize) -> std::io::Result<()> {
        self.pause_turn(remaining_model_requests)
    }

    fn paused_turn_requests(&self) -> Option<usize> {
        None
    }

    fn paused_after_tools(&self) -> bool {
        false
    }

    fn record_model_reply(
        &mut self,
        message: &Message,
        stop: &StopReason,
        _: TokenUsage,
        _: Option<AutoCompactionBoundary>,
    ) -> std::io::Result<()> {
        if *stop == StopReason::ToolUse {
            self.begin_tool_batch(message)
        } else {
            self.append(message, Some(stop))
        }
    }

    fn record_metered_reply(
        &mut self,
        message: &Message,
        stop: &StopReason,
        usage: RecordedUsage,
        boundary: Option<AutoCompactionBoundary>,
    ) -> std::io::Result<()> {
        self.record_model_reply(message, stop, usage.tokens, boundary)
    }

    fn begin_tool_batch(&mut self, message: &Message) -> std::io::Result<()> {
        self.append(message, Some(&StopReason::ToolUse))
    }

    fn dispatch_tools(&mut self, _indices: &[usize]) -> std::io::Result<()> {
        Ok(())
    }

    fn can_defer_tools(&self) -> bool {
        false
    }

    fn defer_tool_batch(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::other(
            "tool deferral requires a saved session journal",
        ))
    }

    fn record_tool_result(&mut self, _index: usize, _output: &ToolOutput) -> std::io::Result<()> {
        Ok(())
    }

    fn record_tool_result_with_context(
        &mut self,
        (_, index): (usize, usize),
        output: &ToolOutput,
        _: Option<&ClassifierContextNote>,
    ) -> std::io::Result<()> {
        self.record_tool_result(index, output)
    }

    fn classifier_contexts(&self) -> Option<&ClassifierContexts> {
        None
    }

    fn record_plan_draft(&mut self, _draft: &str) -> std::io::Result<()> {
        Ok(())
    }

    fn take_pending_tool_results(&mut self) -> Option<Message> {
        None
    }

    fn context_compaction(&self) -> Option<&ContextCompaction> {
        None
    }

    fn record_automatic_compaction(&mut self, _: &ContextCompaction) -> std::io::Result<()> {
        Ok(())
    }

    fn record_instruction_refresh(&mut self, _: &str, _: Range<usize>) -> std::io::Result<()> {
        Ok(())
    }

    fn system_prompt_unrecorded(&self) -> bool {
        false
    }

    fn record_summary_usage(&mut self, _: RecordedUsage) -> std::io::Result<()> {
        Ok(())
    }

    fn context_usage(&self) -> Option<TokenUsage> {
        None
    }

    fn finish_tool_batch(&mut self, message: &Message) -> std::io::Result<()> {
        self.append(message, None)
    }

    fn finish_ended_conversation(&mut self, message: &Message) -> std::io::Result<()> {
        self.append(message, Some(&end_conversation::stop()))
    }

    fn finish_tool_batch_with_approval(
        &mut self,
        message: &Message,
        _context: &ContextCompaction,
        _permission_mode: &str,
    ) -> std::io::Result<()> {
        self.finish_tool_batch(message)
    }
}
