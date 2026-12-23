use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use noa_code_core::{ToolContext, ToolOutput};
use serde::de::DeserializeOwned;
use serde_json::Value;

mod bash;
mod bash_diff;
mod bash_read;
pub mod cgroup;
pub mod checkpoints;
mod context;
mod critical_removal;
mod edit;
mod edit_patch;
pub use edit::{
    FileChangeFeedback, FileProposal, MAX_FILE_REVIEW_BYTES, edit_versions, file_proposal,
    with_file_review,
};
pub use edit_patch::{unified_hunks, word_highlights};
pub mod file_mentions;
pub mod hooks;
pub mod lsp;
pub mod mcp;
pub mod memory;
mod notebook;
pub mod output_pattern;
mod permissions;
mod plan;
pub mod plugin_monitors;
pub mod powershell;
pub mod prompt_unicode;
mod question;
mod read;
mod read_image;
mod read_page;
mod read_pdf;
mod read_state;
mod rules;
mod sandbox;
mod search;
mod shell_snapshot;
mod structured_output;
pub mod subprocess;
mod text_encoding;
mod tool_sets;
mod verify;
mod worktree_include;

pub use context::{
    ContextFiles, DEFAULT_SKILL_LISTING_MAX_DESC_CHARS, ForkedSkill, InlinePlugin,
    InlinePluginFailure, LocalPlugin, PluginDiscovery, PluginPromptCost, PluginPromptInventory,
    SkillContent, SkillEffortRequest, SkillHookRegistrar, SkillHooks, SkillOrigin, SkillShell,
    SkillShellDecision, SkillShellGuard, SkillShellInput, SkillShellRuntime,
    agents::{
        AgentDefinition, AgentMemoryScope, AgentSource, agent_files, directory_agent_files,
        plugin_agent_files, valid_agent_name,
    },
    lint_warnings, project_root, with_inline_skill_hooks, with_skill_effort_requests,
    with_skill_shell_runtime, without_skill_shell,
};
pub use permissions::{
    ClaudePermissionMode, FilePermissions, IgnoredSkillTools, ListedPermissionRule,
    ManagedMonitorNetwork, PermissionDestination, PermissionOperation, PermissionRuleSource,
    PermissionRules, PermissionUpdate, RuleBehavior, SandboxControl, SandboxSettings,
    SkillMarketplacePolicy, SkillPermissions, WebTool, WorktreePaths, active_skill_hooks,
    clamp_bash_output_max_chars, parse_bash_max_output_length, parse_env_truthy,
    parse_glob_timeout_seconds, skill_permits_tool, with_skill_permissions,
};
pub use plan::{PlanAction, PlanDraft, PlanFile, PlanTool};
pub use powershell::{PowerShell, find_pwsh};
pub use question::AskUserQuestion;
pub use read_image::detect_inline_image;
pub use read_state::{ReadState, with_read_state};
pub use rules::{InstructionExcludes, PathInstructions, frontmatter, scalar_field};
pub use sandbox::{PermissionMode, resolve_shell_binary, sandbox_backend, sandbox_probe};
pub use search::{Glob, Grep};
pub use shell_snapshot::ShellSnapshot;
pub use structured_output::StructuredOutput;
pub use tempfile::TempDir;

pub fn tempdir() -> std::io::Result<TempDir> {
    tempdir_in(std::env::temp_dir())
}

pub fn tempdir_in(directory: impl AsRef<Path>) -> std::io::Result<TempDir> {
    tempfile::tempdir_in(directory.as_ref().canonicalize()?)
}

#[cfg(unix)]
#[test]
fn temporary_workspace_uses_the_same_path_as_its_canonical_children() {
    let root = tempfile::tempdir().unwrap();
    let alias = root.path().join("alias");
    std::os::unix::fs::symlink(root.path(), &alias).unwrap();
    let workspace = tempdir_in(alias).unwrap();
    assert_eq!(workspace.path(), workspace.path().canonicalize().unwrap());
}

#[cfg(unix)]
pub fn private_tempdir_in(directory: &std::path::Path) -> std::io::Result<TempDir> {
    use std::os::unix::fs::PermissionsExt;

    tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(directory)
}

#[derive(Clone)]
pub struct MarketplacePattern(regex::Regex);

impl MarketplacePattern {
    pub fn compile(pattern: &str) -> Option<Self> {
        regex::Regex::new(pattern).ok().map(Self)
    }

    pub fn matches(&self, value: &str) -> bool {
        self.0.is_match(value)
    }
}
pub use verify::{VerificationPlan, Verify};
pub use worktree_include::WorktreeIncludes;

pub(crate) use bash::{
    BASH_DEFAULT_TIMEOUT_SECS, BASH_MAX_OUTPUT_CHARS, keep_tail, read_stream_tail,
    reports_permission_denial, stream_tail,
};
pub use bash::{Bash, BashProcess, BashProcessResult, ChildGroup, PreparedBash};
pub use read::Read;
pub(crate) use read::{READ_MAX_LINE_CHARS, READ_WHOLE_FILE_BYTES, Reader, default_read_tokens};
pub use tool_sets::{
    default_tools, default_tools_with_file_feedback, default_tools_with_permissions,
    default_tools_with_plan, default_tools_with_plan_and_shell, read_tools,
    read_tools_with_permissions, session_read_tools, session_tools_with_file_feedback,
};
mod approval;
pub use approval::{
    PermissionClock, PermissionPhase, PermissionReplacement, PermissionReply,
    measure_permission_wait, request as request_approval,
    request_result as request_approval_result, track_permission_wait, with_approval,
    with_approval_result, with_permission_prompt, without_permission_prompt,
};
pub type Approval = fn(ApprovalRequest<'_>) -> bool;

#[derive(Clone, Copy)]
pub enum ApprovalRequest<'a> {
    Command(&'a str),
    ProtectedPath(&'a Path),
    Tool {
        name: &'static str,
        target: &'a str,
    },
    McpSkill {
        target: &'a str,
        remember: Option<&'a Arc<AtomicBool>>,
    },
    CriticalRemoval {
        command: &'a str,
        reason: &'a str,
        approval: RemovalApproval,
    },
    BashWithAuto {
        command: &'a str,
        switch_to_auto: &'a AtomicBool,
    },
    TimedTool {
        target: &'a str,
        timed_out: &'a Arc<AtomicBool>,
        countdown: ApprovalCountdown,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalCountdown {
    AutoReview,
    CriticalRemoval,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemovalApproval {
    Prompt,
    Timed,
    TerminalOnly,
}

#[derive(Clone, Default)]
pub struct ProtectedPaths(Arc<[PathBuf]>);

impl ProtectedPaths {
    pub fn in_worktree(&self, paths: &WorktreePaths) -> Self {
        let protected: Vec<_> = self
            .0
            .iter()
            .cloned()
            .chain(self.0.iter().filter_map(|path| paths.in_worktree(path)))
            .collect();
        Self(protected.into())
    }

    pub fn new(cwd: &Path, paths: &[String]) -> Self {
        let mut protected = Vec::new();
        for path in paths {
            let path = cwd.join(path.trim_end_matches("/**"));
            if let Ok(target) = path.canonicalize()
                && target != path
            {
                protected.push(target);
            }
            protected.push(path);
        }
        Self(protected.into())
    }

    fn covers(&self, path: &Path) -> bool {
        self.0.iter().any(|prefix| path.starts_with(prefix))
    }
}

fn parse<T: DeserializeOwned>(input: Value) -> Result<T, ToolOutput> {
    serde_json::from_value(input).map_err(|e| ToolOutput::rejected(format!("invalid input: {e}")))
}

fn resolve(cx: &ToolContext, path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cx.cwd.join(path)
    }
}

#[cfg(test)]
mod tests;
