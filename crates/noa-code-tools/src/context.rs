use std::collections::BTreeMap;
use std::future::Future;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use noa_code_core::ToolOutput;
use serde_json::{Map, Value};

use crate::{Approval, PermissionRules, SkillPermissions};

pub(crate) mod agents;
mod context_tool;
mod plugins;
mod skill_catalog;
mod skill_listing;
mod skill_lookup;
mod skill_preparation;
mod skill_tool;
mod skills;
#[cfg(test)]
mod tests;
mod workspace;

pub use plugins::{
    InlinePlugin, InlinePluginFailure, LocalPlugin, PLUGIN_COMPONENTS, PluginDiscovery,
    PluginPromptCost, PluginPromptInventory,
};
pub use skills::project_root;
pub use skills::{
    SkillEffortRequest, SkillHookRegistrar, SkillShell, SkillShellDecision, SkillShellGuard,
    SkillShellInput, SkillShellRuntime, with_inline_skill_hooks, with_skill_effort_requests,
    with_skill_shell_runtime, without_skill_shell,
};

const MAX_CONTEXT_BYTES: u64 = 128 * 1024;
const MAX_PRELOADED_SKILLS: usize = 32;
pub const DEFAULT_SKILL_LISTING_MAX_DESC_CHARS: usize = 1_536;

#[derive(Clone, Copy)]
struct SkillListingLimits {
    max_desc_chars: usize,
    char_budget: Option<usize>,
}

impl Default for SkillListingLimits {
    fn default() -> Self {
        Self {
            max_desc_chars: DEFAULT_SKILL_LISTING_MAX_DESC_CHARS,
            char_budget: None,
        }
    }
}

#[derive(Clone)]
pub struct ContextFiles {
    files: BTreeMap<String, PathBuf>,
    cwd: PathBuf,
    project_root: PathBuf,
    skills_dir: Option<String>,
    personal_config: Option<PathBuf>,
    policy_skills_dir: Option<PathBuf>,
    bare: bool,
    catalog: Arc<RwLock<SkillCatalog>>,
    skill_changes: Arc<tokio::sync::Notify>,
    rules: Arc<PermissionRules>,
    approve: Approval,
    fork_handler: Option<Arc<ForkHandler>>,
    skill_observer: Option<Arc<SkillObserver>>,
}

pub enum SkillContent {
    Inline {
        body: String,
        permissions: SkillPermissions,
        effort: Option<String>,
        model: Option<String>,
    },
    Fork(ForkedSkill),
    Shell(Box<SkillShell>),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SkillOrigin {
    File(PathBuf),
    Manifest { path: PathBuf, name: String },
}

impl SkillOrigin {
    pub fn path(&self) -> &Path {
        match self {
            Self::File(path) | Self::Manifest { path, .. } => path,
        }
    }
}

#[derive(Clone)]
pub struct SkillHooks {
    pub name: String,
    pub origin: SkillOrigin,
    pub source: &'static str,
    pub root: PathBuf,
    pub plugin_id: Option<Arc<str>>,
    pub plugin_options: Option<Arc<BTreeMap<String, String>>>,
    pub definitions: Map<String, Value>,
}

#[derive(Clone)]
pub struct ForkedSkill {
    pub origin: SkillOrigin,
    pub name: String,
    pub body: String,
    pub agent: String,
    pub background: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub disallowed_tools: Vec<String>,
    pub permissions: SkillPermissions,
}

impl ForkedSkill {
    pub async fn expand_effort(&mut self) -> io::Result<()> {
        if let Some(effort) =
            skills::resolve_effort(&self.body, self.effort.as_deref(), self.model.as_deref())
                .await?
        {
            self.body = self.body.replace(skills::EFFORT_PLACEHOLDER, &effort);
        }
        Ok(())
    }
}

type ForkHandler =
    dyn Fn(ForkedSkill, PathBuf) -> Pin<Box<dyn Future<Output = ToolOutput> + Send>> + Send + Sync;
type SkillObserver = dyn Fn(String) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync;

impl SkillContent {
    pub async fn expand_effort(&mut self) -> io::Result<()> {
        let (body, level, fork_model) = self.effort_template();
        if let Some(effort) = skills::resolve_effort(body, level, fork_model).await? {
            match self {
                Self::Inline { body, .. } => {
                    *body = body.replace(skills::EFFORT_PLACEHOLDER, &effort);
                }
                Self::Fork(skill) => {
                    skill.body = skill.body.replace(skills::EFFORT_PLACEHOLDER, &effort);
                }
                Self::Shell(shell) => shell.substitute_effort(&effort),
            }
        }
        Ok(())
    }

    fn effort_template(&self) -> (&str, Option<&str>, Option<&str>) {
        match self {
            Self::Inline { body, effort, .. } => (body, effort.as_deref(), None),
            Self::Fork(skill) => (&skill.body, skill.effort.as_deref(), skill.model.as_deref()),
            Self::Shell(shell) => shell.template.effort_template(),
        }
    }

    pub fn inline_model(&self) -> Option<&str> {
        match self {
            Self::Inline { model, .. } => model.as_deref(),
            Self::Shell(shell) => shell.template.inline_model(),
            Self::Fork(_) => None,
        }
    }

    fn permissions(&self) -> &SkillPermissions {
        match self {
            Self::Inline { permissions, .. } => permissions,
            Self::Fork(skill) => &skill.permissions,
            Self::Shell(shell) => shell.permissions(),
        }
    }

    fn inline(self) -> io::Result<String> {
        match self {
            Self::Inline { body, .. } => Ok(body),
            Self::Fork(_) => Err(io::Error::other("skill requires a subagent")),
            Self::Shell(script) => script.template.inline(),
        }
    }
}

#[derive(Default)]
struct SkillCatalog {
    revision: u64,
    directories: Vec<PathBuf>,
    entries: BTreeMap<String, skills::Skill>,
    excluded_plain: BTreeMap<String, skills::Skill>,
    plugins: Arc<[LocalPlugin]>,
    adopt_personal: bool,
    adopt_project: bool,
    plain_skills_locked: bool,
    listing_limits: SkillListingLimits,
    watched: Option<WatchedSkills>,
}

struct WatchedSkills {
    directories: Vec<PathBuf>,
    accepted: skills::NativeSkills,
    protected: bool,
}

pub struct SkillReload {
    path: PathBuf,
    skill: Option<(skills::Skill, Option<String>)>,
}

fn contained_file(cwd: &Path, path: &Path) -> Option<PathBuf> {
    let canonical = path.canonicalize().ok()?;
    (canonical.starts_with(cwd) && canonical.is_file()).then_some(canonical)
}

fn checked_context_file(root: &Path, path: &Path, rules: &PermissionRules) -> Option<PathBuf> {
    if !rules.permits_context_file(path) {
        return None;
    }
    contained_file(root, path).filter(|resolved| rules.permits_context_file(resolved))
}

pub(crate) fn read_context(path: &Path) -> std::io::Result<String> {
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(MAX_CONTEXT_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_CONTEXT_BYTES {
        return Err(std::io::Error::other("project context exceeds 128 KiB"));
    }
    Ok(text)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

pub fn lint_warnings(diff: &str, patterns: &[String]) -> Result<Vec<String>, regex::Error> {
    let patterns = regex::RegexSet::new(patterns)?;
    Ok(diff
        .lines()
        .filter_map(|line| {
            let added = line.strip_prefix('+')?;
            (!added.starts_with("++ ") && patterns.is_match(added)).then(|| added.to_owned())
        })
        .take(20)
        .collect())
}
