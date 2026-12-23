use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use noa_code_agent::{
    Agent, AgentMessage, AgentMessageBody, Delegate, DelegatedTask, Delegation, FallbackModel,
    HARNESS_PROMPT, Interrupt, MessageLog, PlanningClient, SendMessage, SessionAgent,
    SessionConfig, SessionJournal, SessionResume, SharedTool, TeamMessageRole, response_text,
};
use noa_code_core::{
    Block, Message, ModelClient, ModelError, Request, Response, Role, StopReason, Tool,
    ToolContext, ToolOutput, TurnEffort,
};
use noa_code_tools::memory::MemoryDirectory;
use noa_code_tools::{
    AgentDefinition, AgentSource, ClaudePermissionMode, ContextFiles, LocalPlugin, PermissionMode,
    PermissionRules, ProtectedPaths, ReadState, SkillShellRuntime, WorktreePaths,
};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::managed_sessions::random_session_id;
use crate::providers::{Api, Backend};
use crate::tool_selection::Selection;
use crate::{
    background_tasks, lsp, mcp, runtime, sdk_hooks, settings, shell_mode, shutdown, tui, worktree,
};

use super::catalog::Catalog;
use super::child_run::{run_child, run_child_from};
use super::child_skill::ChildSkillModel;
use super::delegator::{DelegationScope, Delegator, ParentModel};
use super::followups::{ChildConversation, Followups};
use super::forks::{ConversationFork, ConversationForks};
use super::observer::QuietAgent;
use super::profile_context::{agent_profile_context, apply_memory_prompt};
use super::report::{finish_worktree, report};
use super::revival::{MemoryRevival, Revival, RevivalHistory, run_saved};
use super::selection::from_flag;
use super::store::{McpProfile, SavedAgent, Store};
use super::teammate_tools::{TeammatePlanTool, teammate_tool};
use super::*;

mod builtin_agents;
mod child_runs;
mod file_reads;
mod handoff;
mod mcp_servers;
mod model_forks;
mod profile_memory_hooks;
mod promotion;
mod resume;
mod skills;
mod support;
mod teammate_followups;
mod teammate_revival;
mod teammates;

use support::{
    AGENT_FOLLOWUP, ChildModel, ScopedHookModel, file_tools_agent, move_team, revival_delegator,
};
