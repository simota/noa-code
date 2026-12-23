use std::path::Path;
use std::sync::atomic::Ordering;

use super::{
    Access, ClaudePermissionMode, PermissionRules, PlanShell, SkillPermissions, rule_parts, shell,
    whole_tool,
};

impl PermissionRules {
    pub fn shell_approval_required(&self) -> bool {
        self.active_mode() == Some(ClaudePermissionMode::Auto)
            || self.shell_requires_confirmation()
            || !self.sandbox_settings().auto_allow()
                && !self.any_rule_set(|rules| rules.allow_bash)
                && (matches!(
                    self.active_mode(),
                    Some(
                        ClaudePermissionMode::Manual
                            | ClaudePermissionMode::AcceptEdits
                            | ClaudePermissionMode::DontAsk
                    )
                ) || self.deny_prompts)
    }

    pub fn configure_plan_shell(&self, review: bool, bypass: bool) {
        let policy = if bypass
            && self
                .validate_mode(ClaudePermissionMode::BypassPermissions)
                .is_ok()
        {
            PlanShell::Bypass
        } else if review && self.validate_mode(ClaudePermissionMode::Auto).is_ok() {
            PlanShell::Review
        } else {
            PlanShell::Ask
        };
        *self.plan_shell.write().expect("plan shell policy") = policy;
    }

    pub fn reviews_plan_shell(&self) -> bool {
        self.plan_shell_policy() == PlanShell::Review
    }

    fn plan_shell_policy(&self) -> PlanShell {
        *self.plan_shell.read().expect("plan shell policy")
    }

    pub fn set_classify_all_shell(&self, enabled: bool) {
        self.classify_all_shell.store(enabled, Ordering::Relaxed);
    }

    pub fn set_skip_critical_removal_in_bypass(&self, enabled: bool) {
        self.skip_critical_removal_in_bypass
            .store(enabled, Ordering::Relaxed);
    }

    pub fn skip_critical_removal_in_bypass(&self) -> bool {
        self.skip_critical_removal_in_bypass.load(Ordering::Relaxed)
    }

    pub fn set_isolate_peer_machines(&self, enabled: bool) {
        self.isolate_peer_machines.store(enabled, Ordering::Relaxed);
    }

    pub fn isolate_peer_machines(&self) -> bool {
        self.isolate_peer_machines.load(Ordering::Relaxed)
    }

    pub fn set_job_dir(&self, job_dir: Option<&Path>) {
        let tmp = job_dir
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(|dir| {
                let tmp = dir.join("tmp");
                tmp.canonicalize().unwrap_or(tmp)
            });
        *self.job_tmp_dir.write().expect("job tmp dir") = tmp;
    }

    pub(super) fn in_job_tmp(&self, requested: &Path, actual: &Path) -> bool {
        let guard = self.job_tmp_dir.read().expect("job tmp dir");
        let Some(root) = guard.as_deref() else {
            return false;
        };
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        self.in_workspace(&root, requested, actual)
    }

    pub fn shell_allow_patterns(&self) -> Vec<String> {
        self.with_rule_sets_for(false, None, |sets| {
            sets.iter()
                .flat_map(|rules| rules.shell_rules.iter())
                .filter(|(_, access)| **access == Access::Allow)
                .map(|(pattern, _)| pattern.clone())
                .collect()
        })
    }

    pub fn can_preapprove_read_command(&self, command: &str) -> bool {
        !self.only_managed_permission_rules()
            && !self.has_read_restrictions()
            && !self.planning()
            && !(self.active_mode() == Some(ClaudePermissionMode::Auto)
                && self.classify_all_shell.load(Ordering::Relaxed))
            && shell::preapprovable_read(command)
            && self.shell_command_restriction("Bash", command) == Access::Allow
            && self
                .shell_command_access_for("Bash", command, false, None, false)
                .requires_approval()
    }

    pub fn auto_mode_allow_cleanup_reason(rule: &str) -> Option<&'static str> {
        let (tool, pattern) = rule_parts(rule);
        match tool {
            "Bash" | "bash" => {
                if whole_tool(pattern) || pattern.is_some_and(shell::ignored_auto_allow) {
                    Some("Ignored in auto mode")
                } else if pattern.is_some_and(shell::destructive_allow) {
                    Some("Allows a potentially destructive command")
                } else {
                    None
                }
            }
            "Monitor" | "monitor" if whole_tool(pattern) => Some("Ignored in auto mode"),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn shell_command_access(&self, name: &str, command: &str) -> Access {
        self.bash_command_access(name, command, self.sandbox_settings().auto_allow())
    }

    pub(crate) fn bash_command_access(
        &self,
        name: &str,
        command: &str,
        auto_allow: bool,
    ) -> Access {
        self.shell_command_access_for(name, command, true, None, auto_allow)
    }

    pub(crate) fn skill_command_access(
        &self,
        command: &str,
        cwd: &Path,
        skill: &SkillPermissions,
    ) -> Access {
        let include_grants = shell::allows_skill_grant(cwd, command);
        self.shell_command_access_for(
            "Bash",
            command,
            include_grants,
            include_grants.then_some(skill),
            false,
        )
    }

    fn shell_command_access_for(
        &self,
        name: &str,
        command: &str,
        include_skills: bool,
        extra_skill: Option<&SkillPermissions>,
        auto_allow: bool,
    ) -> Access {
        let tool = if name == "Monitor" { name } else { "bash" };
        if !self.permits_tool(tool) {
            return Access::Deny;
        }
        let explicit = self.shell_command_restriction(name, command);
        if explicit != Access::Allow {
            return explicit;
        }
        if self.planning() {
            let access = match self.plan_shell_policy() {
                PlanShell::Bypass => Access::Allow,
                PlanShell::Review
                    if crate::hooks::tool_approved(tool) && shell::read_only(command) =>
                {
                    Access::Allow
                }
                PlanShell::Review => Access::Review,
                PlanShell::Ask if shell::read_only(command) => Access::Allow,
                PlanShell::Ask => Access::Ask,
            };
            return self.apply_prompt_mode(access);
        }
        let auto = self.active_mode() == Some(ClaudePermissionMode::Auto);
        if name == "Bash" && !auto && auto_allow {
            return Access::Allow;
        }
        if auto
            && extra_skill.is_some_and(|skill| {
                skill.allows_shell(&self.settings.read().expect("file permissions"), command)
            })
        {
            return Access::Allow;
        }
        let classify_all_shell = auto && self.classify_all_shell.load(Ordering::Relaxed);
        let monitor_allowed =
            name == "Monitor" && !auto && self.any_rule_set(|rules| rules.allow_monitor);
        let prompts_for_shell = matches!(
            self.active_mode(),
            Some(
                ClaudePermissionMode::Manual
                    | ClaudePermissionMode::AcceptEdits
                    | ClaudePermissionMode::DontAsk
            )
        ) || self.deny_prompts;
        if !crate::hooks::tool_approved(tool)
            && !monitor_allowed
            && self.with_rule_sets_for(include_skills, extra_skill, |sets| {
                (auto || prompts_for_shell && !sets.iter().any(|rules| rules.allow_bash))
                    && (classify_all_shell
                        || !shell::allowed(
                            command,
                            sets.iter()
                                .flat_map(|rules| rules.shell_rules.iter())
                                .filter(|(pattern, access)| {
                                    **access == Access::Allow
                                        && (!auto || !shell::ignored_auto_allow(pattern))
                                })
                                .map(|(pattern, _)| pattern.as_str()),
                        ))
            })
        {
            self.apply_prompt_mode(self.implicit_approval())
        } else {
            Access::Allow
        }
    }

    pub(crate) fn shell_command_restriction(&self, name: &str, command: &str) -> Access {
        let restriction = self.with_rule_sets(|sets| {
            shell::restriction(command, sets.iter().flat_map(|rules| &rules.shell_rules))
        });
        if self.shell_requires_confirmation_for(name) {
            restriction.max(Access::Ask)
        } else {
            restriction
        }
    }

    pub fn permits_bash_auto_mode_switch(&self, command: &str) -> bool {
        matches!(
            self.active_mode(),
            Some(ClaudePermissionMode::Manual | ClaudePermissionMode::AcceptEdits)
        ) && !self.prompts_disabled()
            && self.validate_mode(ClaudePermissionMode::Auto).is_ok()
            && self.permits_tool("bash")
            && self.shell_command_restriction("Bash", command) == Access::Allow
    }

    pub(crate) fn shell_requires_confirmation(&self) -> bool {
        self.any_rule_set(|rules| rules.ask_bash)
    }

    pub(crate) fn shell_requires_confirmation_for(&self, name: &str) -> bool {
        self.shell_requires_confirmation()
            || name == "Monitor" && self.any_rule_set(|rules| rules.monitor == Access::Ask)
    }
}
