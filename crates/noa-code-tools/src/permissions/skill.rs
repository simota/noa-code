use std::cell::RefCell;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;

use super::{PermissionFiles, RuleSet, rule_parts, shell};

pub type SkillMarketplacePolicy = dyn Fn(&str, &Value, Option<&str>) -> bool + Send + Sync;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoredSkillTools {
    pub name: Arc<str>,
    pub source: &'static str,
    pub policy: &'static str,
}

#[derive(Clone)]
pub(crate) struct SkillMarketplace {
    pub name: String,
    pub source: Value,
    pub canonical_path: Option<String>,
}

#[derive(Clone, Default)]
pub(crate) enum SkillGrantSource {
    #[default]
    Standard,
    InlinePlugin,
    Marketplace(Arc<SkillMarketplace>),
}

#[derive(Clone, Default)]
pub struct SkillPermissions {
    grants: Option<Arc<RuleSet>>,
    allowed_rules: Arc<[String]>,
    only: Option<&'static [&'static str]>,
    denied: Arc<[String]>,
    source: SkillGrantSource,
    declares_local_hooks: bool,
    invocation: Option<(Arc<str>, &'static str)>,
    hooks: Option<Arc<crate::context::SkillHooks>>,
}

tokio::task_local! {
    static ACTIVE_SKILLS: RefCell<Vec<SkillPermissions>>;
}

impl SkillPermissions {
    pub fn only_tools(names: &'static [&'static str]) -> Self {
        Self {
            only: Some(names),
            ..Self::default()
        }
    }

    pub(crate) fn new(
        (name, source_label): (&str, &'static str),
        project: &Path,
        allowed: Vec<String>,
        denied: Vec<String>,
        source: SkillGrantSource,
        declares_local_hooks: bool,
    ) -> Result<Self, &'static str> {
        let grants = if allowed.is_empty() {
            None
        } else {
            let mut grants = RuleSet::default();
            grants.add_allow_rules(project, project, allowed.iter().map(String::as_str))?;
            Some(Arc::new(grants))
        };
        let invocation = grants.is_some().then(|| (Arc::from(name), source_label));
        Ok(Self {
            grants,
            allowed_rules: allowed.into(),
            only: None,
            denied: denied.into(),
            source,
            declares_local_hooks,
            invocation,
            hooks: None,
        })
    }

    pub(crate) fn with_hooks(mut self, hooks: Option<crate::context::SkillHooks>) -> Self {
        self.hooks = hooks.map(Arc::new);
        self
    }

    pub fn hooks(&self) -> Option<&crate::context::SkillHooks> {
        self.hooks.as_deref()
    }

    fn grants(&self, settings: &PermissionFiles) -> Option<&RuleSet> {
        let grants = self.grants.as_deref()?;
        (!self.note_ignored_tools(settings)).then_some(grants)
    }

    pub(super) fn allowed_rules(&self, settings: &PermissionFiles) -> &[String] {
        self.grants(settings).map_or(&[], |_| &self.allowed_rules)
    }

    pub(super) fn note_ignored_tools(&self, settings: &PermissionFiles) -> bool {
        let Some((name, source)) = &self.invocation else {
            return false;
        };
        let policy = if settings.managed_only && !self.keeps_managed_grants(settings) {
            "allowManagedPermissionRulesOnly"
        } else if settings.skill_hooks_locked && self.declares_local_hooks {
            "strictPluginOnlyCustomization"
        } else {
            return false;
        };
        let mut ignored = settings
            .ignored_skill_tools
            .lock()
            .expect("ignored skill tools");
        if !ignored
            .iter()
            .any(|entry| entry.name == *name && entry.source == *source && entry.policy == policy)
        {
            ignored.push(IgnoredSkillTools {
                name: name.clone(),
                source,
                policy,
            });
        }
        true
    }

    fn keeps_managed_grants(&self, settings: &PermissionFiles) -> bool {
        match &self.source {
            SkillGrantSource::InlinePlugin => true,
            SkillGrantSource::Standard => false,
            SkillGrantSource::Marketplace(market) => settings
                .skill_marketplace_policy
                .as_ref()
                .is_some_and(|policy| {
                    policy(
                        &market.name,
                        &market.source,
                        market.canonical_path.as_deref(),
                    )
                }),
        }
    }

    pub(super) fn allows_shell(&self, settings: &PermissionFiles, command: &str) -> bool {
        self.grants(settings).is_some_and(|rules| {
            rules.allow_bash
                || shell::allowed(command, rules.shell_rules.keys().map(String::as_str))
        })
    }

    pub(crate) fn activate(self) {
        if self.grants.is_some() || !self.denied.is_empty() || self.only.is_some() {
            let _ = ACTIVE_SKILLS.try_with(|active| active.borrow_mut().push(self));
        }
    }

    fn denies(&self, name: &str) -> bool {
        self.only.is_some_and(|tools| !tools.contains(&name))
            || self.denied.iter().any(|rule| {
                let (tool, _) = rule_parts(rule);
                tool == "*"
                    || tool.eq_ignore_ascii_case(name)
                    || matches!(tool.to_ascii_lowercase().as_str(), "agent" | "task")
                        && matches!(name, "Agent" | "explore")
                    || tool.eq_ignore_ascii_case("AskUserQuestion") && name == "ask_user"
                    || tool.eq_ignore_ascii_case("Skill") && name == "project_context"
                    || tool.starts_with("mcp__")
                        && (tool
                            .strip_suffix('*')
                            .is_some_and(|prefix| name.starts_with(prefix))
                            || name
                                .strip_prefix(tool)
                                .is_some_and(|rest| rest.starts_with("__")))
            })
    }
}

pub async fn with_skill_permissions<T>(
    initial: impl IntoIterator<Item = SkillPermissions>,
    work: impl Future<Output = T>,
) -> T {
    ACTIVE_SKILLS
        .scope(RefCell::new(initial.into_iter().collect()), work)
        .await
}

pub fn skill_permits_tool(name: &str) -> bool {
    ACTIVE_SKILLS
        .try_with(|active| !active.borrow().iter().any(|skill| skill.denies(name)))
        .unwrap_or(true)
}

pub fn active_skill_hooks() -> Vec<Arc<crate::context::SkillHooks>> {
    ACTIVE_SKILLS
        .try_with(|active| {
            active
                .borrow()
                .iter()
                .filter_map(|skill| skill.hooks.clone())
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn with_grants<T>(
    regular: &[&RuleSet],
    settings: &PermissionFiles,
    include_active: bool,
    extra: Option<&SkillPermissions>,
    inspect: impl FnOnce(&[&RuleSet]) -> T,
) -> T {
    let extra = extra.and_then(|skill| skill.grants(settings));
    let mut inspect = Some(inspect);
    if include_active
        && let Ok(result) = ACTIVE_SKILLS.try_with(|active| {
            let active = active.borrow();
            let mut grants = active
                .iter()
                .filter_map(|skill| skill.grants(settings))
                .peekable();
            let inspect = inspect.take().expect("permission callback");
            if grants.peek().is_none() && extra.is_none() {
                inspect(regular)
            } else {
                let rules = regular
                    .iter()
                    .copied()
                    .chain(grants)
                    .chain(extra)
                    .collect::<Vec<_>>();
                inspect(&rules)
            }
        })
    {
        return result;
    }
    let inspect = inspect.expect("permission callback");
    if let Some(extra) = extra {
        let rules = regular.iter().copied().chain([extra]).collect::<Vec<_>>();
        inspect(&rules)
    } else {
        inspect(regular)
    }
}
