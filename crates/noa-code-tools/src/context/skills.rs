use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::SkillOrigin;
use crate::PermissionRules;
use crate::permissions::SkillGrantSource;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SkillKind {
    Legacy,
    Command,
    Native,
}

#[derive(Clone)]
pub(super) struct Skill {
    root: PathBuf,
    origin: SkillOrigin,
    inline: Option<Arc<str>>,
    snapshot: Option<(PathBuf, Arc<str>)>,
    pub description: String,
    model_description: String,
    pub argument_hint: Option<String>,
    model: Option<String>,
    pub user_invocable: bool,
    pub model_invocable: bool,
    pub declares_hooks: bool,
    pub listed: bool,
    policy: bool,
    kind: SkillKind,
    plugin: Option<Arc<BTreeMap<String, String>>>,
    plugin_id: Option<Arc<str>>,
    grant_source: SkillGrantSource,
    rules: Arc<PermissionRules>,
}

pub(super) type NativeSkills = BTreeMap<PathBuf, (Skill, Option<String>)>;

pub(super) struct Discovery<'a> {
    pub legacy_dir: Option<&'a str>,
    pub personal_config: Option<&'a Path>,
    pub policy_skills_dir: Option<&'a Path>,
    pub added_directories: &'a [PathBuf],
    pub bare: bool,
    pub native: Option<&'a NativeSkills>,
}

mod discovery;
mod effort;
mod expansion;
mod frontmatter;
mod plugin;
mod runtime;
mod shell;
mod skill;
#[cfg(test)]
mod tests;

pub use discovery::project_root;
pub(super) use discovery::{
    discover, native_skill_file, native_skill_paths, project_directories, snapshot_skill,
};
pub(super) use effort::{EFFORT_PLACEHOLDER, resolve_effort};
pub use effort::{SkillEffortRequest, with_skill_effort_requests};
pub(super) use plugin::plugin_skills;
pub(super) use runtime::active_shell_runtime;
pub use runtime::{
    SkillHookRegistrar, SkillShellRuntime, with_inline_skill_hooks, with_skill_shell_runtime,
    without_skill_shell,
};
pub use shell::{SkillShell, SkillShellDecision, SkillShellGuard, SkillShellInput};
