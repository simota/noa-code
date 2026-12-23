use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use super::{Access, ClaudePermissionMode, PermissionRules};
use crate::PermissionMode;

impl PermissionRules {
    pub fn subagent_policy(&self, mode: PermissionMode, protected: &crate::ProtectedPaths) -> u64 {
        let (mut base, managed_only, sandbox_enabled) = {
            let settings = self.settings.read().expect("file permissions");
            (
                settings.combined.rules.clone(),
                settings.managed_only,
                self.sandbox || settings.combined.sandbox.enabled(),
            )
        };
        base.merge(&self.base);
        base.merge(self.cli_grants(managed_only));
        let mut hash = DefaultHasher::new();
        mode.name().hash(&mut hash);
        self.active_mode()
            .map(ClaudePermissionMode::name)
            .hash(&mut hash);
        for files in [&base.read, &base.edit, &base.write] {
            files.whole.hash(&mut hash);
            files.allow_whole.hash(&mut hash);
            files.paths.len().hash(&mut hash);
            for rule in &files.paths {
                (&rule.anchor, &rule.pattern, rule.access).hash(&mut hash);
            }
        }
        base.blocked.hash(&mut hash);
        base.agents.hash(&mut hash);
        base.send_message.unwrap_or_default().hash(&mut hash);
        if base.stop_task != Access::Allow {
            base.stop_task.hash(&mut hash);
        }
        (
            base.ask_bash,
            base.allow_bash,
            sandbox_enabled,
            self.disable_auto,
            self.disable_bypass,
            self.deny_prompts,
        )
            .hash(&mut hash);
        let exact: BTreeSet<_> = base
            .shell_rules
            .iter()
            .filter_map(|(pattern, access)| {
                (*access == Access::Allow && !pattern.contains('*')).then_some(pattern)
            })
            .collect();
        exact.hash(&mut hash);
        for (pattern, access) in &base.shell_rules {
            if !exact.contains(pattern) {
                (pattern, access).hash(&mut hash);
            }
        }
        if !base.web.is_empty() {
            base.web.hash(&mut hash);
        }
        (
            &self.workspace_reads,
            &self.workspace_writes,
            &self.worktree,
        )
            .hash(&mut hash);
        if let Some(root) = &self.restricted_file_root {
            root.hash(&mut hash);
        }
        for rule in &self.eval_read_grants.paths {
            (&rule.anchor, &rule.pattern).hash(&mut hash);
        }
        self.additional_directories().hash(&mut hash);
        let sandbox = self.sandbox_settings();
        if sandbox.strict_network() || sandbox.write_paths().next().is_some() {
            sandbox.strict_network().hash(&mut hash);
            sandbox.write.hash(&mut hash);
            sandbox.repository_write.hash(&mut hash);
        }
        for (matcher, access) in &base.mcp_rules {
            (matcher.as_str(), access).hash(&mut hash);
        }
        let session = self.session.read().expect("session permissions");
        if managed_only {
            for entry in session
                .rules
                .iter()
                .filter(|((access, _), _)| *access != Access::Allow)
            {
                entry.hash(&mut hash);
            }
        } else if !session.rules.is_empty() {
            session.rules.hash(&mut hash);
        }
        protected.0.hash(&mut hash);
        hash.finish()
    }
}
