use super::{Access, ClaudePermissionMode, PermissionRules, WebTool, skill_permits_tool};
use crate::PermissionMode;

impl PermissionRules {
    pub fn can_use_shell(&self) -> bool {
        !self.sandbox_settings().enabled() && self.can_use_bash()
    }

    pub fn can_use_bash(&self) -> bool {
        let sandbox = self.sandbox_settings();
        (!sandbox.enabled() || sandbox.unsupported().is_empty())
            && !self.any_rule_set(|rules| rules.blocked.contains("bash"))
            && !self.has_path_restrictions(sandbox.enabled())
    }

    pub(crate) fn mcp_access(&self, tool: &str, mode: PermissionMode) -> Access {
        self.mcp_access_for([tool], mode)
    }

    pub(crate) fn mcp_permission_prompt_access(&self, tool: &str, mode: PermissionMode) -> Access {
        let effective = if self.planning() && mode != PermissionMode::ReadOnly {
            PermissionMode::WorkspaceWrite
        } else {
            self.sandbox_mode(mode)
        };
        self.mcp_access_for_mode([tool], effective)
    }

    pub fn permits_mcp_tool(&self, qualified_name: &str) -> bool {
        skill_permits_tool(qualified_name) && self.mcp_rule(qualified_name) != Some(Access::Deny)
    }

    pub fn names_mcp_server(&self, server: &str) -> bool {
        self.any_rule_set(|rules| rules.named_mcp_servers.contains(server))
    }

    pub(crate) fn mcp_access_for<'a>(
        &self,
        tools: impl IntoIterator<Item = &'a str>,
        mode: PermissionMode,
    ) -> Access {
        self.mcp_access_for_mode(tools, self.sandbox_mode(mode))
    }

    fn mcp_access_for_mode<'a>(
        &self,
        tools: impl IntoIterator<Item = &'a str>,
        mode: PermissionMode,
    ) -> Access {
        if mode == PermissionMode::ReadOnly {
            return Access::Deny;
        }
        let mut hook_approved = false;
        let explicit = tools
            .into_iter()
            .filter_map(|tool| {
                hook_approved |= crate::hooks::tool_approved(tool);
                if skill_permits_tool(tool) {
                    self.mcp_rule(tool)
                } else {
                    Some(Access::Deny)
                }
            })
            .max();
        self.apply_prompt_mode(explicit.unwrap_or(
            if mode == PermissionMode::Full || hook_approved {
                Access::Allow
            } else {
                self.implicit_approval()
            },
        ))
    }

    pub(crate) fn mcp_rule(&self, tool: &str) -> Option<Access> {
        self.with_rule_sets(|sets| {
            sets.iter()
                .flat_map(|rules| &rules.mcp_rules)
                .filter(|(rule, _)| rule.is_match(tool))
                .map(|(_, access)| *access)
                .max()
        })
    }

    fn has_path_restrictions(&self, sandbox_attached: bool) -> bool {
        self.workspace_reads.is_some()
            || self.any_rule_set(|rules| {
                [&rules.read, &rules.edit, &rules.write]
                    .into_iter()
                    .any(|files| files.restricted_except_sandbox(sandbox_attached))
            })
    }

    pub fn has_read_restrictions(&self) -> bool {
        self.restricted_file_root.is_some()
            || self.workspace_reads.is_some()
            || self.any_rule_set(|rules| rules.read.restricted())
    }

    pub fn permits_pane_workers(&self) -> bool {
        self.can_use_shell()
            && !self.isolated_worktree()
            && self.restricted_file_root.is_none()
            && !self.any_rule_set(|rules| {
                !rules.blocked.is_empty()
                    || rules
                        .shell_rules
                        .values()
                        .any(|&access| access != Access::Allow)
            })
    }

    pub fn permits_external_code_execution(&self) -> bool {
        self.can_use_shell()
            && !self.planning()
            && !self.isolated_worktree()
            && self.restricted_file_root.is_none()
            && !self.any_rule_set(|rules| {
                rules.managed_network_only
                    || !rules.denied_domains.is_empty()
                    || rules
                        .shell_rules
                        .values()
                        .any(|&access| access != Access::Allow)
            })
    }

    pub fn permits_tool(&self, tool: &str) -> bool {
        if !skill_permits_tool(tool) {
            return false;
        }
        if tool == "bash" && !self.can_use_bash()
            || matches!(tool, "verify" | "Monitor") && !self.can_use_shell()
        {
            return false;
        }
        !self.any_rule_set(|rules| {
            rules.blocked.contains(tool)
                || rules.named_tools.get(tool) == Some(&Access::Deny)
                || match tool {
                    "Agent" => rules.agents.get("*") == Some(&Access::Deny),
                    "Skill" => {
                        rules.skills.get("*") == Some(&Access::Deny)
                            || rules.blocked.contains("project_context")
                    }
                    "Workflow" => rules.workflows.get("*") == Some(&Access::Deny),
                    "SendMessage" => rules.send_message == Some(Access::Deny),
                    "TaskStop" => rules.stop_task == Access::Deny,
                    "Monitor" => rules.monitor == Access::Deny,
                    "WebSearch" | "WebFetch" => {
                        rules
                            .web
                            .get(&WebTool::rule(tool, None).expect("web tool rule"))
                            == Some(&Access::Deny)
                    }
                    "read" | "grep" | "glob" => rules.read.whole == Access::Deny,
                    "write" | "edit" | "NotebookEdit" => {
                        rules.read.whole == Access::Deny
                            || rules.edit.whole == Access::Deny
                            || tool == "write" && rules.write.whole == Access::Deny
                            || tool == "NotebookEdit" && rules.notebook == Access::Deny
                    }
                    _ => false,
                }
        })
    }

    pub fn explicitly_allows_end_conversation(&self) -> bool {
        self.any_rule_set(|rules| rules.allow_end_conversation)
    }

    pub fn prompts_disabled(&self) -> bool {
        matches!(self.active_mode(), Some(ClaudePermissionMode::DontAsk)) || self.deny_prompts
    }

    pub fn question_requires_permission_prompt(&self) -> bool {
        self.any_rule_set(|rules| rules.ask_question)
    }

    pub(super) fn apply_prompt_mode(&self, access: Access) -> Access {
        if access.requires_approval() && self.prompts_disabled() {
            Access::Deny
        } else {
            access
        }
    }

    pub(super) fn implicit_approval(&self) -> Access {
        if self.active_mode() == Some(ClaudePermissionMode::Auto) {
            Access::Review
        } else {
            Access::Ask
        }
    }
}
