use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use noa_code_agent::{FileInstructionLookup, Interrupt, SharedTool, SystemPromptUpdate};
use noa_code_tools::{
    Approval, ContextFiles, PermissionMode, ProtectedPaths, VerificationPlan, WorktreePaths,
};

use crate::model_controls::CompactionControls;
use crate::providers::{Api, Backend};
use crate::tool_selection::Selection;
use crate::{background_tasks, lsp, settings, shell_mode, shutdown};

use super::catalog::Catalog;
use super::followups::Followups;

mod assembly;
mod attach;
mod connections;
mod launch;
mod messaging;
mod restore;
mod revive;
mod run;
mod worktrees;

pub(super) use run::AgentRun;
pub(super) use worktrees::ActiveWorktree;

pub(crate) struct Delegator {
    pub(crate) mcp: Option<crate::mcp::Connections>,
    pub(crate) catalog: Arc<Catalog>,
    pub(crate) backend: Backend,
    pub(crate) api: Api,
    pub(crate) model: Arc<RwLock<(String, String)>>,
    pub(crate) settings: settings::Settings,
    pub(crate) compaction: CompactionControls,
    pub(crate) thinking: noa_code_anthropic::ThinkingConfig,
    pub(crate) approve: Approval,
    pub(crate) system_update: Arc<RwLock<SystemPromptUpdate>>,
    pub(crate) primary_instructions: String,
    pub(crate) file_instructions: Option<Arc<FileInstructionLookup>>,
    pub(crate) max_turns: usize,
    pub(crate) permissions: PermissionMode,
    pub(crate) protected: ProtectedPaths,
    pub(crate) verification: Option<VerificationPlan>,
    pub(crate) context_files: ContextFiles,
    pub(crate) language_servers: lsp::Servers,
    pub(crate) appendix: String,
    pub(crate) interactive: bool,
    pub(crate) live_background: bool,
    pub(crate) background_worker: bool,
    pub(crate) selection: Selection,
    pub(crate) cwd: PathBuf,
    pub(crate) background: background_tasks::Tasks,
    pub(crate) shutdown: Option<shutdown::Recording>,
    pub(crate) shell_background: Option<(
        shell_mode::BackgroundKey,
        Option<shell_mode::BackgroundLimits>,
    )>,
    pub(crate) monitor_timeout_ms: Option<u64>,
}

#[derive(Clone)]
pub(super) struct DelegationScope {
    pub(super) tools: Arc<[SharedTool]>,
    pub(super) model: Option<ParentModel>,
    pub(super) remaining: usize,
    pub(super) worktree: Option<WorktreePaths>,
    pub(super) followups: Option<Followups>,
    pub(super) can_send: bool,
    pub(super) interrupt: Option<Interrupt>,
    pub(super) ancestors: Vec<String>,
    pub(super) plan: bool,
}

#[derive(Clone)]
pub(super) struct ParentModel {
    pub(super) model: String,
    pub(super) effort: String,
    pub(super) explicit_effort: Option<String>,
}
