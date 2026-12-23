use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value};

use super::{
    Access, ClaudePermissionMode, PermissionRules, RuleSet, WebTool, rule_parts, strings,
    whole_tool,
};
impl PermissionRules {
    pub fn add_settings(
        &mut self,
        cwd: &Path,
        source_dir: &Path,
        repo_settings: bool,
        settings: &Map<String, Value>,
    ) -> Result<(), &'static str> {
        let permissions = settings.get("permissions").unwrap_or(&Value::Null);
        for (key, access) in [("deny", Access::Deny), ("ask", Access::Ask)] {
            for rule in strings(permissions.get(key)) {
                self.base.add_restriction(cwd, source_dir, rule, access)?;
            }
        }
        if !repo_settings {
            self.add_allow_rules(cwd, source_dir, strings(permissions.get("allow")))?;
        } else {
            for rule in strings(permissions.get("allow")) {
                self.base.add_repository_allow(cwd, source_dir, rule)?;
            }
        }
        self.add_workspace_settings(cwd, repo_settings, permissions);
        self.add_mode_settings(repo_settings, settings, permissions)?;
        self.add_sandbox_settings(source_dir, settings)
    }

    fn add_workspace_settings(&mut self, cwd: &Path, repo_settings: bool, permissions: &Value) {
        if permissions.get("blockReadsOutsideWorkingDirectories") == Some(&Value::Bool(true)) {
            self.workspace_reads = Some(cwd.to_owned());
        }
        if permissions.get("blockWritesOutsideWorkingDirectories") == Some(&Value::Bool(true)) {
            self.workspace_writes = Some(cwd.to_owned());
        }
        if !repo_settings && permissions.get("denyInsteadOfPrompting") == Some(&Value::Bool(true)) {
            self.deny_prompts = true;
        }
    }

    fn add_mode_settings(
        &mut self,
        repo_settings: bool,
        settings: &Map<String, Value>,
        permissions: &Value,
    ) -> Result<(), &'static str> {
        self.disable_auto |= [
            settings.get("disableAutoMode"),
            permissions.get("disableAutoMode"),
        ]
        .into_iter()
        .any(|value| value.and_then(Value::as_str) == Some("disable"));
        self.disable_bypass |= permissions
            .get("disableBypassPermissionsMode")
            .and_then(Value::as_str)
            == Some("disable");
        if let Some(mode) = permissions
            .get("defaultMode")
            .and_then(Value::as_str)
            .and_then(|value| value.parse().ok())
            && (!repo_settings
                || !matches!(
                    mode,
                    ClaudePermissionMode::Auto | ClaudePermissionMode::BypassPermissions
                ))
        {
            if mode == ClaudePermissionMode::BypassPermissions
                && self.restricted_file_root.is_some()
            {
                return Err(Self::RESTRICTED_BYPASS_ERROR);
            }
            *self.mode.write().expect("permission mode") = Some(mode);
        }
        Ok(())
    }

    fn add_sandbox_settings(
        &mut self,
        source_dir: &Path,
        settings: &Map<String, Value>,
    ) -> Result<(), &'static str> {
        let sandbox = settings.get("sandbox").unwrap_or(&Value::Null);
        self.sandbox |= sandbox.get("enabled") == Some(&Value::Bool(true));
        self.base
            .denied_domains
            .extend(strings(sandbox["network"].get("deniedDomains")).map(str::to_ascii_lowercase));
        self.base.managed_network_only |= sandbox["network"]["allowManagedDomainsOnly"] == true;
        let filesystem = &sandbox["filesystem"];
        for (rules, key) in [
            (&mut self.base.read, "denyRead"),
            (&mut self.base.edit, "denyWrite"),
        ] {
            for pattern in strings(filesystem.get(key)) {
                rules.add_sandbox(source_dir, pattern)?;
            }
        }
        Ok(())
    }

    pub fn add_allow_rules<'a>(
        &mut self,
        cwd: &Path,
        source: &Path,
        rules: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), &'static str> {
        self.base.add_allow_rules(cwd, source, rules)
    }

    pub fn add_cli_allow_rules<'a>(
        &mut self,
        cwd: &Path,
        rules: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), &'static str> {
        self.cli_grants.add_allow_rules(cwd, cwd, rules)
    }
}

impl RuleSet {
    fn add_restriction(
        &mut self,
        cwd: &Path,
        source_dir: &Path,
        rule: &str,
        access: Access,
    ) -> Result<(), &'static str> {
        let (tool, pattern) = rule_parts(rule);
        if whole_tool(pattern) {
            self.add_mcp_rule(tool, access)?;
        }
        if let Some(key) = WebTool::rule(tool, pattern) {
            raise(&mut self.web, key, access);
        }
        match tool {
            "Read" | "read" => self.read.add_permission(cwd, source_dir, pattern, access)?,
            "Edit" | "edit" => self.edit.add_permission(cwd, source_dir, pattern, access)?,
            "Write" | "write" => {
                self.write
                    .add_permission(cwd, source_dir, pattern, access)?;
            }
            "Cd" | "cd" => self
                .cd
                .add_cd_permission(cwd, source_dir, pattern, access)?,
            "Grep" | "grep" if whole_tool(pattern) => {
                self.blocked.insert("grep");
            }
            "Glob" | "glob" if whole_tool(pattern) => {
                self.blocked.insert("glob");
            }
            "Bash" | "bash" if access == Access::Ask && whole_tool(pattern) => {
                self.ask_bash = true;
            }
            "Bash" | "bash" if whole_tool(pattern) => {
                self.blocked.insert("bash");
            }
            "Bash" | "bash" => {
                self.add_shell_rule(pattern.unwrap(), access);
            }
            "Agent" | "Task" | "agent" | "task" => {
                let name = named_pattern(pattern);
                raise(&mut self.agents, name.to_owned(), access);
                if matches!(name, "*" | "Explore") {
                    self.blocked.insert("explore");
                }
            }
            "SendMessage" | "sendmessage" => {
                self.send_message = self.send_message.max(Some(access));
            }
            "TaskStop" | "taskstop" => {
                self.stop_task = self.stop_task.max(access);
            }
            "Monitor" | "monitor" if whole_tool(pattern) => {
                self.monitor = self.monitor.max(access);
            }
            "NotebookEdit" | "notebookedit" if whole_tool(pattern) => {
                self.notebook = self.notebook.max(access);
            }
            "EndConversation" | "endconversation" | "*" if whole_tool(pattern) => {
                self.blocked.insert("EndConversation");
            }
            "ToolSearch" | "toolsearch" if access == Access::Deny && whole_tool(pattern) => {
                self.blocked.insert("ToolSearch");
            }
            "WaitForMcpServers" | "waitformcpservers"
                if access == Access::Deny && whole_tool(pattern) =>
            {
                self.blocked.insert("WaitForMcpServers");
            }
            "explore" => {
                self.blocked.insert("explore");
            }
            "Skill" | "skill" => {
                raise(&mut self.skills, named_pattern(pattern).to_owned(), access);
            }
            "Workflow" | "workflow" => {
                raise(
                    &mut self.workflows,
                    named_pattern(pattern).to_owned(),
                    access,
                );
            }
            "project_context" => {
                self.blocked.insert("project_context");
            }
            "AskUserQuestion" | "ask_user" => {
                self.blocked.insert("ask_user");
                if access == Access::Deny {
                    self.blocked.insert(crate::AskUserQuestion::NAME);
                } else {
                    self.ask_question = true;
                }
            }
            "EnterPlanMode" | "enterplanmode" if access == Access::Deny => {
                self.blocked.insert("EnterPlanMode");
            }
            "ExitPlanMode" | "exitplanmode" if access == Access::Deny => {
                self.blocked.insert("ExitPlanMode");
            }
            _ if whole_tool(pattern) => {
                if let Some(name) = NAMED_TOOLS
                    .into_iter()
                    .find(|name| name.eq_ignore_ascii_case(tool))
                {
                    raise(&mut self.named_tools, name, access);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn add_repository_allow(
        &mut self,
        cwd: &Path,
        source_dir: &Path,
        rule: &str,
    ) -> Result<(), &'static str> {
        let (tool, pattern) = rule_parts(rule);
        if matches!(tool, "Cd" | "cd") {
            self.project_cd
                .add_cd_permission(cwd, source_dir, pattern, Access::Allow)?;
        }
        if tool.eq_ignore_ascii_case("EndConversation") && whole_tool(pattern) {
            self.allow_end_conversation = true;
        }
        Ok(())
    }
}

const NAMED_TOOLS: [&str; 15] = [
    "TaskCreate",
    "TaskUpdate",
    "TaskGet",
    "TaskList",
    "TodoWrite",
    "SendUserMessage",
    "ReportFindings",
    "EnterWorktree",
    "ExitWorktree",
    "CronCreate",
    "CronDelete",
    "CronList",
    "ScheduleWakeup",
    "ListAgents",
    "REPL",
];

fn raise<K: Ord>(rules: &mut BTreeMap<K, Access>, key: K, access: Access) {
    let current = rules.entry(key).or_default();
    *current = (*current).max(access);
}

fn named_pattern(pattern: Option<&str>) -> &str {
    pattern
        .map(str::trim)
        .filter(|pattern| !whole_tool(Some(pattern)))
        .unwrap_or("*")
}
