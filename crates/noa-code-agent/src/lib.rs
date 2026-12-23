mod agent;
mod compaction;
mod end_conversation;
mod explore;
mod handoff;
mod instructions;
mod interceptor;
mod interrupt;
mod message_log;
mod model_fallback;
mod model_request;
mod observer;
mod prompt;
mod question;
mod retry;
mod review;
mod session;
mod subagent;
mod tool_use_id;
mod turn;
pub mod model_wire {
    pub use crate::session::{decode_message, decode_stop, encode_message, encode_stop};
}
pub use agent::{
    Agent, AgentTurn, BUDGET_LIMIT_REACHED, FileInstruction, FileInstructionLookup, ForkParent,
    InstructionObserver, Outcome, QueuedInput, abbreviate_tool_description, has_compaction_summary,
    has_file_instruction, response_text,
};
use agent::{TurnTools, UNKNOWN_TOOL_OUTCOME, append_hook_context, record};
pub use compaction::{COMPACTED_REPORT, ContextCompaction, PARTIALLY_COMPACTED_REPORT};
pub use end_conversation::{CONVERSATION_CLOSED, EndConversation, is_conversation_ended};
pub use explore::{Explore, ExploreTask};
pub use handoff::{HANDOFF_END, HANDOFF_START, handoff_brief, handoff_brief_from};
pub use instructions::{
    INSTRUCTION_FILES, InstructionDocument, InstructionPrompt, InstructionSources,
    additional_directory_instruction_imports, additional_directory_instructions,
    system_prompt_with, system_prompt_with_base, system_prompt_with_base_filter,
    system_prompt_with_base_imports, system_prompt_with_user, system_prompt_with_user_filter,
    system_prompt_with_workspace, system_prompt_with_workspace_filter,
    system_prompt_with_workspace_imports, system_prompt_with_workspace_sources, user_instructions,
    validate_saved_instructions,
};
use interceptor::DEFERRED_TOOL_SKIPPED;
pub use interceptor::{
    BatchToolCall, ClassifierContextNote, ClassifierContexts, HookFeedback, HookResponse,
    InterceptedToolRun, MAX_CLASSIFIER_CONTEXT_CHARS, PermissionComment, StopCheck, StopFailure,
    TOOL_DEFERRED, TOOL_DEFERRED_UNAVAILABLE, TOOL_HOOK_STOPPED, ToolBatchFeedback, ToolFeedback,
    ToolInterceptor, ToolInvocation, ToolPreparation, ToolResultContext, ToolRun, ToolRunMetadata,
    ToolRunObserver, is_deferred,
};
pub use interrupt::Interrupt;
pub use message_log::{
    AutoCompactionBoundary, MessageLog, PromptCacheInputs, RecordedUsage, RequestActivity,
    RequestExtensions,
};
pub use model_fallback::{
    AccessFallback, FallbackChain, FallbackModel, PlanningClient, RefusalFallback, RequestModels,
    is_model_access_refusal,
};
pub use model_request::send_with_retry;
use model_request::{RequestMetrics, send_attempts};
pub use noa_code_core::instruction_markdown::relocated_system_contexts;
pub use observer::{ModelContext, Observer, StartHookOutputs, ToolResolution};
pub use prompt::{
    HARNESS_PROMPT, INTERRUPTED_TURN_CONTEXT, OutputStylePrompt, SIMPLE_HARNESS_PROMPT,
    SystemPromptOverride, SystemPromptUpdate, VERIFICATION_FEEDBACK, system_prompt,
};
pub use question::AskUser;
pub use retry::{
    Backoff, Failure, MAX_RETRIES_ENV, OVERLOADED_BASE_DELAY_ENV, OVERLOADED_MAX_DELAY_ENV,
    RETRY_WATCHDOG_ENV, RETRY_WATCHDOG_MAX_WAIT_ENV, Retry, RetryWatchdog, Sleep,
};
pub use review::{
    ReviewInput, review, review_metered, review_with_context, security_review_metered,
};
pub use session::{
    FileCheckpointRef, GoalEvaluation, GoalVerdict, PromptCacheHistory, PromptCacheReply,
    RecalledClipboard, RecalledPrompt, ReplyMetadata, ReviewBaseline, SavedSession, ScheduledRun,
    Session, SessionAgent, SessionConfig, SessionContext, SessionJournal, SessionLogPosition,
    SessionResume, SessionSource, SessionTimeRecorder, SessionTimer, SessionUsage, SessionWorktree,
    TaskInput, UsageRecorder, normalize_session_name, session_time_transcript,
};
pub use subagent::{
    AgentMessage, AgentMessageBody, Delegate, DelegatedTask, Delegation, SendMessage, SharedTool,
    StopTask, TeamMessageRole,
};
pub use tool_use_id::{active_tool_use_id, with_tool_use_id};
pub use turn::{TurnDriver, TurnEvent, TurnSchedule, TurnStep};

#[cfg(test)]
mod tests;
