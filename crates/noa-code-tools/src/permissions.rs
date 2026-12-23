use std::collections::{BTreeMap, BTreeSet};
use std::fs::Metadata;
use std::hash::Hash;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, LazyLock, Mutex, RwLock};

use serde_json::Value;

use crate::hooks::ShellEnvironment;
use crate::{Approval, ApprovalRequest, ToolOutput};

mod agent_access;
mod directories;
mod file_access;
mod file_rules;
mod layers;
mod mode;
mod network;
mod rule_set;
mod sandbox_settings;
mod settings;
mod shell;
mod shell_access;
mod skill;
mod subagent_policy;
mod tool_access;
mod tool_options;
mod updates;
pub(crate) use shell::skill_exit_one_is_success;
pub use skill::{
    IgnoredSkillTools, SkillMarketplacePolicy, SkillPermissions, active_skill_hooks,
    skill_permits_tool, with_skill_permissions,
};
pub(crate) use skill::{SkillGrantSource, SkillMarketplace};

pub use directories::WorktreePaths;
use directories::directory_input;
use file_rules::FileRules;
pub use mode::ClaudePermissionMode;
pub use network::{ManagedMonitorNetwork, WebTool};
pub use sandbox_settings::{SandboxControl, SandboxSettings};
use tool_options::ToolOptions;
pub(crate) use tool_options::default_glob_timeout;
pub use tool_options::{
    clamp_bash_output_max_chars, parse_bash_max_output_length, parse_env_truthy,
    parse_glob_timeout_seconds,
};
pub use updates::{
    ListedPermissionRule, PermissionDestination, PermissionOperation, PermissionRuleSource,
    PermissionUpdate, RuleBehavior,
};

pub(crate) struct WorkspaceReadEntry {
    pub(crate) requested: PathBuf,
    pub(crate) actual: PathBuf,
    pub(crate) metadata: Metadata,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Access {
    #[default]
    Allow,
    Review,
    Ask,
    Deny,
}

impl Access {
    pub(crate) fn reject_denial(self) -> Result<(), ToolOutput> {
        if self == Self::Deny {
            Err(ToolOutput::rejected("denied by Claude Code settings"))
        } else {
            Ok(())
        }
    }

    pub(crate) async fn check_input(
        self,
        approve: Approval,
        request: ApprovalRequest<'_>,
        input: &Value,
    ) -> Result<Option<crate::PermissionReplacement>, ToolOutput> {
        self.reject_denial()?;
        if self.requires_approval() {
            let phase = if self == Self::Review {
                crate::approval::PermissionPhase::AutoReview
            } else {
                crate::approval::PermissionPhase::Initial
            };
            return crate::approval::request_input_at(approve, request, input, phase, || {
                "permission required by Claude Code settings".into()
            })
            .await;
        }
        Ok(None)
    }

    pub(crate) fn requires_approval(self) -> bool {
        matches!(self, Self::Ask | Self::Review)
    }

    pub(crate) fn check(
        self,
        approve: Approval,
        request: ApprovalRequest<'_>,
    ) -> Result<(), ToolOutput> {
        match self {
            Self::Allow => Ok(()),
            Self::Ask | Self::Review => {
                if crate::approval::request_result(approve, request)? {
                    Ok(())
                } else {
                    Err(ToolOutput::rejected(
                        "permission required by Claude Code settings",
                    ))
                }
            }
            Self::Deny => Err(ToolOutput::rejected("denied by Claude Code settings")),
        }
    }
}

#[derive(Clone, Default)]
struct RuleSet {
    read: FileRules,
    edit: FileRules,
    write: FileRules,
    cd: FileRules,
    project_cd: FileRules,
    blocked: BTreeSet<&'static str>,
    agents: BTreeMap<String, Access>,
    skills: BTreeMap<String, Access>,
    workflows: BTreeMap<String, Access>,
    allow_workflows: BTreeSet<String>,
    send_message: Option<Access>,
    stop_task: Access,
    monitor: Access,
    notebook: Access,
    named_tools: BTreeMap<&'static str, Access>,
    ask_bash: bool,
    ask_question: bool,
    allow_bash: bool,
    allow_monitor: bool,
    allow_end_conversation: bool,
    denied_domains: BTreeSet<String>,
    managed_network_only: bool,
    shell_rules: BTreeMap<String, Access>,
    web: BTreeMap<(WebTool, String), Access>,
    mcp_rules: Vec<(regex::Regex, Access)>,
    named_mcp_servers: BTreeSet<String>,
}

#[derive(Clone, Default)]
pub struct PermissionRules {
    base: RuleSet,
    cli_grants: RuleSet,
    session: Arc<RwLock<SessionPermissions>>,
    settings: Arc<RwLock<PermissionFiles>>,
    sandbox: bool,
    workspace_reads: Option<PathBuf>,
    workspace_writes: Option<PathBuf>,
    restricted_file_root: Option<PathBuf>,
    eval_read_grants: FileRules,
    worktree: Option<PathBuf>,
    worktree_paths: Option<Arc<WorktreePaths>>,
    additional_directories: Arc<RwLock<Vec<PathBuf>>>,
    directory_changes: tokio::sync::watch::Sender<()>,
    mode: Arc<RwLock<Option<ClaudePermissionMode>>>,
    classify_all_shell: Arc<AtomicBool>,
    skip_critical_removal_in_bypass: Arc<AtomicBool>,
    isolate_peer_machines: Arc<AtomicBool>,
    job_tmp_dir: Arc<RwLock<Option<PathBuf>>>,
    plan_shell: Arc<RwLock<PlanShell>>,
    disable_auto: bool,
    disable_bypass: bool,
    deny_prompts: bool,
    perforce_mode: Option<bool>,
    tool_options: Box<ToolOptions>,
    shell_environment: ShellEnvironment,
}

type ModeOverride =
    dyn Fn(Option<ClaudePermissionMode>) -> Option<ClaudePermissionMode> + Send + Sync;

struct TeammatePermissionContext {
    origin: Arc<RwLock<Option<ClaudePermissionMode>>>,
    mode: Box<ModeOverride>,
    split_pane: bool,
}

tokio::task_local! {
    static TEAMMATE_PERMISSIONS: TeammatePermissionContext;
}

static EMPTY_RULES: LazyLock<RuleSet> = LazyLock::new(RuleSet::default);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PlanShell {
    #[default]
    Ask,
    Review,
    Bypass,
}

#[derive(Clone, Default)]
struct SessionPermissions {
    rules: BTreeMap<(Access, String), PathBuf>,
    compiled: RuleSet,
    restrictions: RuleSet,
    directories: Vec<PathBuf>,
    removed_directories: BTreeSet<PathBuf>,
    mode: Option<ClaudePermissionMode>,
}

#[derive(Clone, Default)]
struct PermissionFiles {
    sources: Vec<(PathBuf, FilePermissions)>,
    explicit: FilePermissions,
    flags: FilePermissions,
    managed: Vec<FilePermissions>,
    managed_only: bool,
    skill_hooks_locked: bool,
    skill_marketplace_policy: Option<Arc<SkillMarketplacePolicy>>,
    ignored_skill_tools: Arc<Mutex<Vec<IgnoredSkillTools>>>,
    combined: FilePermissions,
}

#[derive(Clone, Default)]
pub struct FilePermissions {
    rules: RuleSet,
    directories: Vec<PathBuf>,
    fixed: RuleSet,
    sandbox: SandboxSettings,
    listed_rules: Vec<(RuleBehavior, String)>,
}

fn whole_tool(pattern: Option<&str>) -> bool {
    pattern.is_none_or(|pattern| pattern.is_empty() || pattern == "*")
}

fn skill_matches(pattern: &str, names: &[&str], arguments: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let (name, expected) = if let Some(name) = pattern.strip_prefix("skill:") {
        (name.trim(), "*")
    } else {
        pattern
            .split_once(char::is_whitespace)
            .unwrap_or((pattern, ""))
    };
    (expected.trim() == "*" || expected.trim() == arguments.trim())
        && names.iter().any(|candidate| {
            *candidate == name || !name.contains(':') && candidate.rsplit(':').next() == Some(name)
        })
}

pub(crate) fn rule_parts(rule: &str) -> (&str, Option<&str>) {
    let rule = rule.trim();
    rule.strip_suffix(')')
        .and_then(|rule| rule.split_once('('))
        .map_or((rule, None), |(tool, pattern)| (tool.trim(), Some(pattern)))
}

pub(crate) fn permission_path_matches(
    cwd: &Path,
    source: &Path,
    pattern: &str,
    path: &Path,
) -> bool {
    let cwd = canonical_or_requested(cwd);
    let Ok(path) = directory_input(&cwd, path) else {
        return false;
    };
    let mut files = FileRules::default();
    files
        .add_permission(&cwd, source, Some(pattern), Access::Allow)
        .is_ok()
        && files.explicitly_allows(&path, &normalize(&path), false, None)
}

fn strings(value: Option<&Value>) -> impl Iterator<Item = &str> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            part => normalized.push(part),
        }
    }
    normalized
}

pub(crate) fn canonical_or_requested(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

#[cfg(test)]
mod tests;
