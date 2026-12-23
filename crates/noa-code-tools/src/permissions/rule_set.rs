use std::path::Path;

use super::{Access, RuleSet, WebTool, rule_parts, whole_tool};

impl RuleSet {
    pub(super) fn add_allow_rules<'a>(
        &mut self,
        cwd: &Path,
        source: &Path,
        rules: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), &'static str> {
        for rule in rules {
            let (tool, pattern) = rule_parts(rule);
            if whole_tool(pattern) {
                self.add_mcp_rule(tool, Access::Allow)?;
            }
            if let Some(key) = WebTool::rule(tool, pattern) {
                self.web.entry(key).or_insert(Access::Allow);
            }
            match tool {
                "Read" | "read" => self
                    .read
                    .add_permission(cwd, source, pattern, Access::Allow)?,
                "Edit" | "edit" => self
                    .edit
                    .add_permission(cwd, source, pattern, Access::Allow)?,
                "Write" | "write" => {
                    self.write
                        .add_permission(cwd, source, pattern, Access::Allow)?
                }
                "Cd" | "cd" => self
                    .cd
                    .add_cd_permission(cwd, source, pattern, Access::Allow)?,
                "Bash" | "bash" if whole_tool(pattern) => self.allow_bash = true,
                "Monitor" | "monitor" if whole_tool(pattern) => self.allow_monitor = true,
                "SendMessage" | "sendmessage" if whole_tool(pattern) => {
                    self.send_message.get_or_insert(Access::Allow);
                }
                "EndConversation" | "endconversation" if whole_tool(pattern) => {
                    self.allow_end_conversation = true;
                }
                "Bash" | "bash" => {
                    self.add_shell_rule(pattern.unwrap(), Access::Allow);
                }
                "Workflow" | "workflow" => {
                    let key = pattern
                        .map(str::trim)
                        .filter(|p| !whole_tool(Some(p)))
                        .unwrap_or("*");
                    self.allow_workflows.insert(key.to_owned());
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn add_shell_rule(&mut self, pattern: &str, access: Access) {
        let current = self.shell_rules.entry(pattern.to_owned()).or_default();
        *current = (*current).max(access);
    }

    pub(super) fn add_mcp_rule(&mut self, tool: &str, access: Access) -> Result<(), &'static str> {
        let builtin = matches!(tool, crate::mcp::LIST_RESOURCES | crate::mcp::READ_RESOURCE);
        let server = tool.strip_prefix("mcp__");
        let server_only =
            server.is_some_and(|name| !name.contains("__") && crate::mcp::valid_name(name));
        if access == Access::Allow {
            let named = if server_only {
                server
            } else {
                server
                    .and_then(|name| name.split_once("__"))
                    .map(|(server, _)| server)
                    .filter(|server| crate::mcp::valid_name(server))
            };
            if !builtin && named.is_none() {
                return Ok(());
            }
            if let Some(name) = named.filter(|name| !name.contains(['*', '?'])) {
                self.named_mcp_servers.insert(name.to_owned());
            }
        } else if !builtin && !tool.contains(['*', '?']) && server.is_none() {
            return Ok(());
        }
        let glob = regex::escape(tool).replace("\\*", ".*").replace("\\?", ".");
        let suffix = if server_only { "(?:__.*)?" } else { "" };
        let matcher =
            regex::Regex::new(&format!("^{glob}{suffix}$")).map_err(|_| "invalid MCP tool rule")?;
        self.mcp_rules.push((matcher, access));
        Ok(())
    }

    pub(super) fn merge(&mut self, other: &Self) {
        for (files, more) in [
            (&mut self.read, &other.read),
            (&mut self.edit, &other.edit),
            (&mut self.write, &other.write),
            (&mut self.cd, &other.cd),
            (&mut self.project_cd, &other.project_cd),
        ] {
            files.whole = files.whole.max(more.whole);
            files.allow_whole |= more.allow_whole;
            files.paths.extend(more.paths.iter().cloned());
        }
        self.blocked.extend(other.blocked.iter().copied());
        for (name, access) in &other.agents {
            let current = self.agents.entry(name.clone()).or_default();
            *current = (*current).max(*access);
        }
        for (pattern, access) in &other.skills {
            let current = self.skills.entry(pattern.clone()).or_default();
            *current = (*current).max(*access);
        }
        for (pattern, access) in &other.workflows {
            let current = self.workflows.entry(pattern.clone()).or_default();
            *current = (*current).max(*access);
        }
        self.allow_workflows
            .extend(other.allow_workflows.iter().cloned());
        self.send_message = self.send_message.max(other.send_message);
        self.stop_task = self.stop_task.max(other.stop_task);
        self.monitor = self.monitor.max(other.monitor);
        self.notebook = self.notebook.max(other.notebook);
        for (&name, &access) in &other.named_tools {
            let current = self.named_tools.entry(name).or_default();
            *current = (*current).max(access);
        }
        self.ask_bash |= other.ask_bash;
        self.ask_question |= other.ask_question;
        self.allow_bash |= other.allow_bash;
        self.allow_monitor |= other.allow_monitor;
        self.allow_end_conversation |= other.allow_end_conversation;
        self.denied_domains
            .extend(other.denied_domains.iter().cloned());
        self.managed_network_only |= other.managed_network_only;
        for (pattern, access) in &other.shell_rules {
            let current = self.shell_rules.entry(pattern.clone()).or_default();
            *current = (*current).max(*access);
        }
        for (key, &access) in &other.web {
            let current = self.web.entry(key.clone()).or_insert(access);
            *current = (*current).max(access);
        }
        self.mcp_rules.extend(other.mcp_rules.iter().cloned());
        self.named_mcp_servers
            .extend(other.named_mcp_servers.iter().cloned());
    }
}
