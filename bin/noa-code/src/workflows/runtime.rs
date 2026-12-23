mod agent_call;
mod bridge;
mod command;
mod interactive_view;
mod progress;
mod records;
mod registry;
mod run_state;
mod tool;

use agent_call::parse_agent_spec;
pub(crate) use agent_call::{
    AgentCallError, AgentCallOutcome, AgentCallSpec, AgentToolCall, ContextBinder,
    WorkflowAgentExecutor,
};
pub(crate) use command::Command;
pub(crate) use interactive_view::run_interactive_view;
use records::count_agent_statuses;
pub(crate) use records::{AgentRecord, AgentStatus, RunStatus};
pub(crate) use registry::{LaunchOptions, LaunchedWorkflow, WorkflowRegistry};
pub(crate) use run_state::RunSnapshot;
pub(crate) use tool::WorkflowTool;

pub(crate) const WORKFLOW_TOOL_NAME: &str = "Workflow";
const MAX_AGENTS_PER_RUN: usize = 1_000;
const MAX_AGENT_ATTEMPTS: usize = 6;
const LARGE_WORKFLOW_DEFAULT_AGENTS: usize = 25;
const LARGE_WORKFLOW_TOKEN_THRESHOLD: u64 = 1_500_000;
