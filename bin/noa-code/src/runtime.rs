use std::borrow::Cow;
use std::io::{self, IsTerminal, Write};
use std::ops::{ControlFlow, Range};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use crossterm::style::Color;
use futures_util::future::BoxFuture;
use noa_code_agent::{
    Agent, AgentTurn, FileCheckpointRef, HANDOFF_END, HANDOFF_START, HookFeedback, Interrupt,
    MessageLog, ModelContext, Observer, Outcome, QueuedInput, RecordedUsage, RequestModels, Retry,
    SessionContext, SessionJournal, StopCheck, StopFailure, TaskInput, ToolInterceptor,
    ToolResolution,
};
use noa_code_anthropic::ThinkingConfig;
use noa_code_core::{
    Block, Message, ModelClient, ModelError, Request, StopReason, TOOL_RESULT_MAX_CHARS,
    TokenUsage, Tool, ToolOutput, ToolSearchCatalog, ToolSpec,
};
use noa_code_noa::{AgentState, Reporter};
use noa_code_tools::checkpoints::{FileCheckpoints, with_checkpoint};
use noa_code_tools::{ReadState, StructuredOutput, with_read_state};
use serde_json::{Value, json};

use crate::sdk_hooks::{
    CompactEvent, CompactFeedback, CompactTrigger, CompactionHooks, StartSource,
};
use crate::{
    agent_profiles, background_tasks, context_view, goal, peer_messaging, print_input,
    print_output, review, side_questions, tui,
};

mod background;
mod compaction;
mod display;
mod idle;
mod interrupt;
mod model_context;
mod notices;
mod observer;
mod peers;
mod plain_input;
mod session_state;
mod stop_hooks;
mod terminal;
#[cfg(test)]
mod tests;
mod tool_display;
mod turn;
mod turn_setup;
mod usage;
mod verification;
mod workspace_review;

pub use compaction::Compaction;
use display::{DisplayMessage, DisplayTurn};
pub(crate) use idle::{IdleModel, IdleRequest};
pub use interrupt::{TurnInterrupt, active_interrupt};
pub use noa_code_agent::VERIFICATION_FEEDBACK;
pub(crate) use notices::tool_rows;
pub(crate) use observer::deferred_tool_resume_disabled;
pub(crate) use plain_input::input_ready;
pub use plain_input::{PlainInput, read_task};
use terminal::LastLine;
pub use terminal::Terminal;
pub use turn::{Runtime, Turn};
pub(crate) use usage::{file_read_room, usage_extensions};
use verification::verify_completion;
pub use verification::{configure_verification_prompt, without_verification_prompt};
pub use workspace_review::Review;

static CONFIGURED_RETRY: std::sync::OnceLock<Retry> = std::sync::OnceLock::new();

pub(crate) fn configured_retry(lookup: impl Fn(&str) -> Option<String>) -> Retry {
    Retry::new(|delay| Box::pin(tokio::time::sleep(delay))).configured(lookup)
}

static SUBAGENT_STALL_TIMEOUT: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();

pub(crate) fn configure_retry(settings: &crate::settings::Settings) {
    let _ = CONFIGURED_RETRY.set(configured_retry(|name| settings.model_environment(name)));
    let _ = SUBAGENT_STALL_TIMEOUT.set(crate::agent_profiles::stall_timeout(|name| {
        settings.model_environment(name)
    }));
}

pub(crate) fn subagent_stall_timeout() -> Duration {
    *SUBAGENT_STALL_TIMEOUT
        .get_or_init(|| crate::agent_profiles::stall_timeout(|name| std::env::var(name).ok()))
}

pub fn retry() -> Retry {
    *CONFIGURED_RETRY.get_or_init(|| configured_retry(|name| std::env::var(name).ok()))
}

pub type History = (Vec<Message>, Option<StopReason>);
