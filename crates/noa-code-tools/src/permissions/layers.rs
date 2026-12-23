use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde_json::{Map, Value, json};

use super::{
    Access, EMPTY_RULES, FilePermissions, FileRules, IgnoredSkillTools, PermissionFiles,
    PermissionRules, RuleBehavior, RuleSet, SandboxSettings, SkillMarketplacePolicy,
    SkillPermissions, TEAMMATE_PERMISSIONS, skill, strings,
};

impl PermissionFiles {
    pub(super) fn refresh(&mut self) {
        let mut combined = FilePermissions::default();
        let admin_required = self.explicit.sandbox.allow_unsandboxed == Some(false)
            || self.managed.iter().any(|layer| {
                layer.sandbox.allow_unsandboxed == Some(false) || layer.fixed.managed_network_only
            });
        for (source, managed) in self
            .sources
            .iter()
            .map(|(_, source)| source)
            .chain([&self.explicit, &self.flags])
            .map(|source| (source, false))
            .chain(self.managed.iter().map(|source| (source, true)))
        {
            if managed || !self.managed_only {
                combined.rules.merge(&source.rules);
            }
            combined.rules.merge(&source.fixed);
            combined.sandbox.merge(&source.sandbox, admin_required);
            for directory in &source.directories {
                if !combined.directories.contains(directory) {
                    combined.directories.push(directory.clone());
                }
            }
        }
        if admin_required {
            combined.sandbox.repository_write.clear();
        }
        self.combined = combined;
    }
}

impl FilePermissions {
    pub fn compile(
        cwd: &Path,
        source: &Path,
        workspace: bool,
        value: &Map<String, Value>,
        approved: &Map<String, Value>,
    ) -> Result<Self, &'static str> {
        Self::compile_with_workspace_grants(cwd, source, workspace, value, approved, false)
    }

    pub fn compile_with_workspace_grants(
        cwd: &Path,
        source: &Path,
        workspace: bool,
        value: &Map<String, Value>,
        approved: &Map<String, Value>,
        workspace_grants: bool,
    ) -> Result<Self, &'static str> {
        let mut compiler = PermissionRules::default();
        let rules = json!({"permissions":value.get("permissions")});
        compiler.add_settings(cwd, source, workspace, rules.as_object().unwrap())?;
        let approved_allows = strings(approved.get("allow")).collect::<BTreeSet<_>>();
        let allows = || {
            strings(value.get("permissions").and_then(|v| v.get("allow")))
                .filter(|rule| !workspace || workspace_grants || approved_allows.contains(rule))
        };
        if workspace {
            compiler.add_allow_rules(cwd, source, allows())?;
        }
        let mut listed_rules = allows()
            .map(|rule| (RuleBehavior::Allow, rule.to_owned()))
            .collect::<Vec<_>>();
        for behavior in [RuleBehavior::Ask, RuleBehavior::Deny] {
            listed_rules.extend(
                strings(
                    value
                        .get("permissions")
                        .and_then(|v| v.get(behavior.name())),
                )
                .map(|rule| (behavior, rule.to_owned())),
            );
        }
        let approved_dirs = strings(approved.get("additionalDirectories")).collect::<BTreeSet<_>>();
        let directories = strings(
            value
                .get("permissions")
                .and_then(|v| v.get("additionalDirectories")),
        )
        .filter_map(|path| {
            let directory = PermissionRules::directory_target(cwd, Path::new(path)).ok()?;
            (!workspace
                || workspace_grants
                || approved_dirs.contains(path) && Path::new(path) == directory)
                .then_some(directory)
        })
        .filter(|root| root != cwd)
        .collect();
        let mut fixed = PermissionRules::default();
        let sandbox = json!({"sandbox": value.get("sandbox")});
        fixed.add_settings(cwd, source, workspace, sandbox.as_object().unwrap())?;
        for files in [&mut fixed.base.read, &mut fixed.base.edit] {
            for path in &mut files.paths {
                path.sandbox = true;
            }
        }
        let mut sandbox =
            SandboxSettings::read(value, source, workspace, !workspace || workspace_grants);
        if cfg!(target_os = "macos") {
            let denied = &mut sandbox.denied;
            for (rules, patterns) in [
                (
                    [&mut compiler.base.read, &mut fixed.base.read],
                    &mut denied.read_patterns,
                ),
                (
                    [&mut compiler.base.edit, &mut fixed.base.edit],
                    &mut denied.write_patterns,
                ),
            ] {
                for path in rules
                    .into_iter()
                    .flat_map(|files| files.paths.iter_mut())
                    .filter(|path| path.access == Access::Deny)
                {
                    match path.seatbelt_regex() {
                        Some(pattern) => {
                            patterns.insert(pattern);
                            path.sandbox = true;
                        }
                        None if path.pattern.contains(['*', '?', '[']) => path.sandbox = false,
                        None => (),
                    }
                }
            }
        }
        Ok(Self {
            rules: compiler.base,
            directories,
            fixed: fixed.base,
            sandbox,
            listed_rules,
        })
    }
}

impl PermissionRules {
    pub(super) fn cli_grants(&self, managed_only: bool) -> &RuleSet {
        let split_pane = TEAMMATE_PERMISSIONS
            .try_with(|context| context.split_pane && Arc::ptr_eq(&context.origin, &self.mode))
            .unwrap_or(false);
        if managed_only || split_pane {
            &EMPTY_RULES
        } else {
            &self.cli_grants
        }
    }

    pub(super) fn with_rule_sets<T>(&self, inspect: impl FnOnce(&[&RuleSet]) -> T) -> T {
        self.with_rule_sets_for(true, None, inspect)
    }

    pub(super) fn with_rule_sets_for<T>(
        &self,
        include_skills: bool,
        extra_skill: Option<&SkillPermissions>,
        inspect: impl FnOnce(&[&RuleSet]) -> T,
    ) -> T {
        let session = self.session.read().expect("session permissions");
        let settings = self.settings.read().expect("file permissions");
        let regular = [
            &self.base,
            self.cli_grants(settings.managed_only),
            &settings.combined.rules,
            if settings.managed_only {
                &session.restrictions
            } else {
                &session.compiled
            },
        ];
        skill::with_grants(&regular, &settings, include_skills, extra_skill, inspect)
    }

    pub fn only_managed_permission_rules(&self) -> bool {
        self.settings.read().expect("file permissions").managed_only
    }

    pub(crate) fn note_ignored_skill_tools(&self, permissions: &SkillPermissions) {
        let settings = self.settings.read().expect("file permissions");
        permissions.note_ignored_tools(&settings);
    }

    pub(crate) fn skill_tool_grants<'a>(&self, permissions: &'a SkillPermissions) -> &'a [String] {
        permissions.allowed_rules(&self.settings.read().expect("file permissions"))
    }

    pub(crate) fn ignored_skill_tools(&self) -> Vec<IgnoredSkillTools> {
        self.settings
            .read()
            .expect("file permissions")
            .ignored_skill_tools
            .lock()
            .expect("ignored skill tools")
            .clone()
    }

    pub fn replace_managed_permissions(
        &self,
        managed_only: bool,
        skill_hooks_locked: bool,
        layers: Vec<FilePermissions>,
        skill_marketplace_policy: Option<Arc<SkillMarketplacePolicy>>,
    ) {
        let mut settings = self.settings.write().expect("file permissions");
        settings.managed = layers;
        settings.managed_only = managed_only;
        settings.skill_hooks_locked = skill_hooks_locked;
        settings.skill_marketplace_policy = skill_marketplace_policy;
        self.refresh_file_permissions(&mut settings);
    }

    pub fn set_explicit_permissions(&self, layer: FilePermissions) {
        let mut settings = self.settings.write().expect("file permissions");
        settings.explicit = layer;
        self.refresh_file_permissions(&mut settings);
    }

    pub fn replace_file_permissions(&self, path: PathBuf, layer: FilePermissions) {
        self.set_file_permissions(path, layer, false);
    }

    pub fn update_file_permissions(&self, path: PathBuf, layer: FilePermissions) {
        self.set_file_permissions(path, layer, true);
    }

    pub fn replace_flag_permissions(&self, permissions: FilePermissions) {
        let mut settings = self.settings.write().expect("file permissions");
        settings.flags = permissions;
        self.refresh_file_permissions(&mut settings);
    }

    pub fn preview_flag_permissions(&self, flags: &FilePermissions) -> Self {
        let mut settings = self.settings.read().expect("file permissions").clone();
        settings.flags = flags.clone();
        settings.refresh();
        Self {
            settings: Arc::new(RwLock::new(settings)),
            ..self.clone()
        }
    }

    fn set_file_permissions(
        &self,
        path: PathBuf,
        mut layer: FilePermissions,
        preserve_sandbox: bool,
    ) {
        let mut state = self.settings.write().expect("file permissions");
        let old = state.sources.iter_mut().find(|(source, _)| source == &path);
        if let Some((_, old)) = old {
            if preserve_sandbox {
                layer.fixed = std::mem::take(&mut old.fixed);
                layer.sandbox = std::mem::take(&mut old.sandbox);
            }
            *old = layer;
        } else {
            if preserve_sandbox {
                layer.fixed = RuleSet::default();
                layer.sandbox = SandboxSettings::default();
            }
            state.sources.push((path, layer));
        }
        self.refresh_file_permissions(&mut state);
    }

    fn refresh_file_permissions(&self, state: &mut PermissionFiles) {
        state.refresh();
        self.directory_changes.send_modify(|_| {});
    }

    pub(super) fn any_rule_set(&self, predicate: impl FnMut(&RuleSet) -> bool) -> bool {
        self.with_rule_sets(|sets| sets.iter().copied().any(predicate))
    }

    pub(super) fn rule_access(&self, access: impl FnMut(&RuleSet) -> Access) -> Access {
        self.with_rule_sets(|sets| sets.iter().copied().map(access).max().unwrap_or_default())
    }

    pub(super) fn file_access(
        &self,
        files: impl Fn(&RuleSet) -> &FileRules,
        requested: &Path,
        actual: &Path,
        directory: bool,
    ) -> Access {
        self.rule_access(|rules| {
            files(rules).access(requested, actual, directory, self.worktree_paths.as_deref())
        })
    }

    pub(super) fn file_allow(
        &self,
        files: impl Fn(&RuleSet) -> &FileRules,
        requested: &Path,
        actual: &Path,
        directory: bool,
    ) -> bool {
        self.any_rule_set(|rules| {
            files(rules).explicitly_allows(
                requested,
                actual,
                directory,
                self.worktree_paths.as_deref(),
            )
        })
    }
}
