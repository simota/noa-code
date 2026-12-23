use serde_json::Value;

use super::{
    Access, ClaudePermissionMode, FilePermissions, PermissionRules, RuleBehavior, rule_parts,
    skill_matches, whole_tool,
};
use crate::{Approval, ApprovalRequest, PermissionMode, ToolOutput};

impl PermissionRules {
    fn agent_access(&self, name: &str) -> Access {
        self.apply_prompt_mode(self.rule_access(|rules| {
            rules
                .agents
                .get("*")
                .copied()
                .unwrap_or_default()
                .max(rules.agents.get(name).copied().unwrap_or_default())
        }))
    }

    pub(crate) fn skill_access(&self, names: &[&str], arguments: &str) -> Access {
        self.apply_prompt_mode(self.rule_access(|rules| {
            if rules.blocked.contains("project_context") {
                return Access::Deny;
            }
            rules
                .skills
                .iter()
                .filter_map(|(pattern, &access)| {
                    skill_matches(pattern, names, arguments).then_some(access)
                })
                .max()
                .unwrap_or_default()
        }))
    }

    pub(crate) fn mcp_skill_access(
        &self,
        names: &[&str],
        arguments: &str,
        policy: crate::mcp::SkillApprovalPolicy<'_>,
    ) -> (Access, bool) {
        let mode = self.active_mode();
        if policy.mode == PermissionMode::ReadOnly && mode != Some(ClaudePermissionMode::Plan) {
            return (Access::Deny, false);
        }
        let matches =
            |rule: &str| skill_matches(rule, names, arguments) || skill_matches(rule, names, "");
        let restrictions = self.rule_access(|rules| {
            rules
                .skills
                .iter()
                .filter_map(|(rule, &access)| {
                    (access >= Access::Ask && matches(rule)).then_some(access)
                })
                .max()
                .unwrap_or_default()
        });
        if restrictions != Access::Allow {
            return (self.apply_prompt_mode(restrictions), false);
        }
        let settings = self.settings.read().expect("file permissions");
        let user = (!settings.managed_only)
            .then_some(policy.user_settings)
            .flatten()
            .and_then(|path| {
                settings
                    .sources
                    .iter()
                    .find(|(source, _)| source == path)
                    .map(|(_, layer)| layer)
            });
        let allowed = |layer: &FilePermissions, check: &dyn Fn(&str) -> bool| {
            layer.listed_rules.iter().any(|(behavior, rule)| {
                let (tool, pattern) = rule_parts(rule);
                *behavior == RuleBehavior::Allow
                    && matches!(tool, "Skill" | "skill")
                    && check(
                        pattern
                            .filter(|pattern| !whole_tool(Some(pattern)))
                            .unwrap_or("*"),
                    )
            })
        };
        let allow_version =
            user.is_some_and(|layer| allowed(layer, &|pattern| pattern == policy.version_rule));
        let allow_all = policy.allow_all_versions
            && user
                .into_iter()
                .chain(&settings.managed)
                .any(|layer| allowed(layer, &matches));
        let plan_requires_prompt =
            mode == Some(ClaudePermissionMode::Plan) && !policy.bypass_available;
        let access = if plan_requires_prompt {
            Access::Ask
        } else if allow_version
            || !policy.nested
                && (allow_all
                    || mode == Some(ClaudePermissionMode::BypassPermissions)
                    || mode.is_none() && policy.mode == PermissionMode::Full)
        {
            Access::Allow
        } else if policy.nested {
            Access::Ask
        } else {
            self.implicit_approval()
        };
        (
            self.apply_prompt_mode(access),
            !plan_requires_prompt && !settings.managed_only,
        )
    }

    pub fn permits_agent(&self, name: &str) -> bool {
        self.agent_access(name) != Access::Deny
    }

    pub fn authorize_agent(&self, name: &str, approve: Approval) -> Result<(), ToolOutput> {
        self.agent_access(name).check(
            approve,
            ApprovalRequest::Tool {
                name: "Agent",
                target: name,
            },
        )
    }

    pub async fn authorize_agent_launch(
        &self,
        name: &str,
        approve: Approval,
        input: &Value,
    ) -> Result<Option<crate::PermissionReplacement>, ToolOutput> {
        let access = match self.agent_access(name) {
            Access::Allow
                if self.active_mode() == Some(ClaudePermissionMode::Auto)
                    && !crate::hooks::tool_approved("Agent") =>
            {
                self.apply_prompt_mode(Access::Review)
            }
            access => access,
        };
        let target = format!("{name} {input}");
        access
            .check_input(
                approve,
                ApprovalRequest::Tool {
                    name: "Agent",
                    target: &target,
                },
                input,
            )
            .await
    }

    pub async fn review_agent_launch_rewrite(
        &self,
        name: &str,
        replacement: &crate::PermissionReplacement,
    ) -> Result<Option<Value>, ToolOutput> {
        let access = self.agent_access(name);
        access.reject_denial()?;
        if replacement.from_hook
            && (access == Access::Ask || self.active_mode() == Some(ClaudePermissionMode::Auto))
        {
            let target = format!("{name} {}", replacement.input);
            return crate::approval::confirm_rewrite(
                ApprovalRequest::Tool {
                    name: "Agent",
                    target: &target,
                },
                &replacement.input,
            )
            .await;
        }
        Ok(None)
    }

    fn send_message_access(&self) -> Access {
        let explicit =
            self.with_rule_sets(|sets| sets.iter().filter_map(|rules| rules.send_message).max());
        self.apply_prompt_mode(explicit.unwrap_or_else(|| {
            if (self.active_mode() == Some(ClaudePermissionMode::Auto)
                || self.planning() && self.reviews_plan_shell())
                && !crate::hooks::tool_approved("SendMessage")
            {
                Access::Review
            } else {
                Access::Allow
            }
        }))
    }

    pub async fn authorize_send_message(
        &self,
        approve: Approval,
        input: &Value,
    ) -> Result<Option<crate::PermissionReplacement>, ToolOutput> {
        self.send_message_access()
            .check_input(
                approve,
                ApprovalRequest::Tool {
                    name: "SendMessage",
                    target: &input.to_string(),
                },
                input,
            )
            .await
    }

    pub async fn authorize_cross_machine_send_message(
        &self,
        approve: Approval,
        input: &Value,
    ) -> Result<Option<crate::PermissionReplacement>, ToolOutput> {
        let access = if self.prompts_disabled() {
            Access::Deny
        } else {
            Access::Ask
        };
        access
            .check_input(
                approve,
                ApprovalRequest::Tool {
                    name: "SendMessage",
                    target: &input.to_string(),
                },
                input,
            )
            .await
    }

    pub async fn review_send_message_rewrite(
        &self,
        replacement: &crate::PermissionReplacement,
    ) -> Result<Option<Value>, ToolOutput> {
        let access = self.send_message_access();
        access.reject_denial()?;
        if replacement.from_hook && access.requires_approval() {
            return crate::approval::confirm_rewrite(
                ApprovalRequest::Tool {
                    name: "SendMessage",
                    target: &replacement.input.to_string(),
                },
                &replacement.input,
            )
            .await;
        }
        Ok(None)
    }

    pub fn authorize_task_stop(&self, target: &str, approve: Approval) -> Result<(), ToolOutput> {
        self.apply_prompt_mode(self.rule_access(|rules| rules.stop_task))
            .check(
                approve,
                ApprovalRequest::Tool {
                    name: "TaskStop",
                    target,
                },
            )
    }

    pub fn authorize_named_tool(
        &self,
        name: &'static str,
        target: &str,
        approve: Approval,
    ) -> Result<(), ToolOutput> {
        let access =
            self.rule_access(|rules| rules.named_tools.get(name).copied().unwrap_or_default());
        if access == Access::Ask && crate::hooks::tool_approved(name) {
            return Ok(());
        }
        self.apply_prompt_mode(access)
            .check(approve, ApprovalRequest::Tool { name, target })
    }

    pub async fn authorize_workflow(
        &self,
        saved: Option<&str>,
        same_script_as: &[String],
        approve: Approval,
        input: &Value,
        (launch_consented, interactive): (bool, bool),
    ) -> Result<bool, ToolOutput> {
        let target = saved.unwrap_or("a script Claude wrote");
        let request = ApprovalRequest::Tool {
            name: "Workflow",
            target,
        };
        let names: Vec<&str> = saved
            .into_iter()
            .chain(same_script_as.iter().map(String::as_str))
            .collect();
        let access = self.rule_access(|rules| {
            names.iter().fold(
                rules.workflows.get("*").copied().unwrap_or_default(),
                |access, name| access.max(rules.workflows.get(*name).copied().unwrap_or_default()),
            )
        });
        if access == Access::Deny {
            return Access::Deny.check(approve, request).map(|()| false);
        }
        let hook_approved = crate::hooks::tool_approved("Workflow") && !self.planning();
        if access == Access::Ask {
            if hook_approved {
                return Ok(false);
            }
            return self
                .apply_prompt_mode(Access::Ask)
                .check(approve, request)
                .map(|()| false);
        }
        let explicitly_allowed = self.any_rule_set(|rules| {
            rules.allow_workflows.contains("*")
                || saved.is_some_and(|name| rules.allow_workflows.contains(name))
        });
        let mode = self.active_mode();
        let auto = mode == Some(ClaudePermissionMode::Auto);
        if explicitly_allowed
            || hook_approved
            || mode == Some(ClaudePermissionMode::BypassPermissions)
            || auto && launch_consented
        {
            return Ok(false);
        }
        if auto && !interactive {
            return self
                .apply_prompt_mode(Access::Review)
                .check_input(approve, request, input)
                .await
                .map(|_| false);
        }
        self.apply_prompt_mode(Access::Ask)
            .check(approve, request)
            .map(|()| auto)
    }
}
