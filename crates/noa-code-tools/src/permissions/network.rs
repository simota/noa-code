use std::collections::BTreeSet;
use std::hash::Hash;

use serde_json::Value;

use super::{Access, ClaudePermissionMode, PermissionRules, rule_parts, strings, whole_tool};
use crate::{Approval, ApprovalRequest, ToolOutput};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Hash)]
pub enum WebTool {
    Search,
    Fetch,
}

impl WebTool {
    pub fn name(self) -> &'static str {
        match self {
            Self::Search => "WebSearch",
            Self::Fetch => "WebFetch",
        }
    }

    pub(super) fn rule(tool: &str, pattern: Option<&str>) -> Option<(Self, String)> {
        let kind = match tool {
            "WebSearch" | "websearch" => Self::Search,
            "WebFetch" | "webfetch" => Self::Fetch,
            _ => return None,
        };
        if whole_tool(pattern) {
            return Some((kind, String::new()));
        }
        let domain = pattern?
            .trim()
            .strip_prefix("domain:")?
            .trim()
            .trim_end_matches('.');
        (kind == Self::Fetch && !domain.is_empty()).then(|| (kind, domain.to_ascii_lowercase()))
    }
}

#[derive(Default)]
pub struct ManagedMonitorNetwork {
    denied: BTreeSet<String>,
    allowed: BTreeSet<String>,
    managed_only: bool,
}

impl ManagedMonitorNetwork {
    pub fn add_settings(&mut self, settings: &Value) {
        let network = &settings["sandbox"]["network"];
        self.denied
            .extend(strings(network.get("deniedDomains")).map(str::to_ascii_lowercase));
        self.allowed
            .extend(strings(network.get("allowedDomains")).map(str::to_ascii_lowercase));
        for (key, domains) in [("allow", &mut self.allowed), ("deny", &mut self.denied)] {
            domains.extend(
                strings(settings["permissions"].get(key)).filter_map(|rule| {
                    let (tool, pattern) = rule_parts(rule);
                    let (kind, domain) = WebTool::rule(tool, pattern)?;
                    (kind == WebTool::Fetch && !domain.is_empty()).then_some(domain)
                }),
            );
        }
        if let Some(enabled) = network["allowManagedDomainsOnly"].as_bool() {
            self.managed_only = enabled;
        }
    }

    pub(super) fn permits(&self, host: &str, port: u16) -> bool {
        !self
            .denied
            .iter()
            .any(|entry| network_domain_matches(entry, host, port))
            && (!self.managed_only
                || self
                    .allowed
                    .iter()
                    .any(|entry| network_domain_matches(entry, host, port)))
    }
}

fn network_domain_matches(entry: &str, host: &str, port: u16) -> bool {
    let (pattern, required_port) = entry
        .rsplit_once(':')
        .filter(|(host, _)| !host.contains(':') || host.starts_with('['))
        .and_then(|(host, port)| Some((host, port.parse::<u16>().ok()?)))
        .unwrap_or((entry, port));
    let pattern = pattern.trim_end_matches('.');
    required_port == port
        && (pattern == "*"
            || pattern == host
            || pattern.strip_prefix("*.").is_some_and(|base| {
                host.strip_suffix(base)
                    .is_some_and(|prefix| prefix.ends_with('.'))
            }))
}

fn web_domain_matches(pattern: &str, host: &str) -> bool {
    if pattern == "*" || pattern == host {
        return true;
    }
    if pattern.contains(':') {
        return network_domain_matches(pattern, host, 443);
    }
    let subdomains = pattern.strip_prefix("*.");
    let mut labels = host.rsplit('.');
    subdomains.unwrap_or(pattern).rsplit('.').all(|part| {
        labels
            .next()
            .is_some_and(|label| domain_label_matches(part, label))
    }) && labels.next().is_some() == subdomains.is_some()
}

fn domain_label_matches(pattern: &str, label: &str) -> bool {
    let mut parts = pattern.split('*');
    let prefix = parts.next().expect("domain label pattern");
    let Some(suffix) = parts.next_back() else {
        return prefix == label;
    };
    let Some(mut remaining) = label
        .strip_prefix(prefix)
        .and_then(|label| label.strip_suffix(suffix))
    else {
        return false;
    };
    for part in parts {
        let Some((_, rest)) = remaining.split_once(part) else {
            return false;
        };
        remaining = rest;
    }
    true
}

impl PermissionRules {
    pub fn permits_automatic_network_command(&self, command: &str) -> bool {
        self.can_use_shell()
            && !self.planning()
            && self.permits_tool("bash")
            && self.shell_command_restriction("Bash", command) == Access::Allow
            && !self.any_rule_set(|rules| {
                rules.managed_network_only || !rules.denied_domains.is_empty()
            })
    }

    fn web_rule(&self, tool: WebTool, host: Option<&str>) -> Option<Access> {
        let host = host.map(|host| host.trim_end_matches('.').to_ascii_lowercase());
        self.with_rule_sets(|sets| {
            sets.iter()
                .flat_map(|rules| &rules.web)
                .filter(|((kind, domain), _)| {
                    *kind == tool
                        && (domain.is_empty()
                            || host
                                .as_deref()
                                .is_some_and(|host| web_domain_matches(domain, host)))
                })
                .map(|(_, access)| *access)
                .max()
        })
    }

    pub async fn approve_web_tool(
        &self,
        tool: WebTool,
        target: &str,
        host: Option<&str>,
        approve: Approval,
        input: &Value,
    ) -> Result<Option<crate::PermissionReplacement>, ToolOutput> {
        let name = tool.name();
        let access = self.web_rule(tool, host).unwrap_or_else(|| {
            if self.active_mode() == Some(ClaudePermissionMode::BypassPermissions)
                || crate::hooks::tool_approved(name)
            {
                Access::Allow
            } else {
                Access::Ask
            }
        });
        self.apply_prompt_mode(access)
            .check_input(approve, ApprovalRequest::Tool { name, target }, input)
            .await
    }

    pub fn permits_web_replacement(
        &self,
        tool: WebTool,
        host: Option<&str>,
        from_hook: bool,
    ) -> bool {
        match self.web_rule(tool, host) {
            Some(Access::Deny) => false,
            Some(Access::Ask) if from_hook => false,
            _ => true,
        }
    }

    pub fn permits_web_fetch_redirect(&self, host: Option<&str>) -> bool {
        if self.restricted_file_root.is_some() {
            self.web_rule(WebTool::Fetch, host) == Some(Access::Allow)
        } else {
            self.permits_web_replacement(WebTool::Fetch, host, true)
        }
    }

    pub(crate) fn check_monitor_socket_host(
        &self,
        host: &str,
        port: u16,
        managed: &ManagedMonitorNetwork,
    ) -> Result<(), ToolOutput> {
        if !self.permits_tool("Monitor") {
            return Err(ToolOutput::rejected(
                "Monitor is denied by Claude Code settings.",
            ));
        }
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if !managed.permits(&host, port)
            || self.any_rule_set(|rules| {
                rules
                    .denied_domains
                    .iter()
                    .any(|entry| network_domain_matches(entry, &host, port))
            })
        {
            return Err(ToolOutput::rejected(
                "WebSocket host is denied by Claude Code settings.",
            ));
        }
        Ok(())
    }

    pub(crate) fn monitor_socket_access(&self) -> Access {
        if !self.shell_requires_confirmation_for("Monitor")
            && (self.active_mode() == Some(ClaudePermissionMode::BypassPermissions)
                || crate::hooks::tool_approved("Monitor")
                || self.active_mode() != Some(ClaudePermissionMode::Auto)
                    && self.any_rule_set(|rules| rules.allow_monitor))
        {
            Access::Allow
        } else {
            let access = if self.shell_requires_confirmation_for("Monitor") {
                Access::Ask
            } else {
                self.implicit_approval()
            };
            self.apply_prompt_mode(access)
        }
    }
}
