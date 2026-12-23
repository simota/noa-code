use std::collections::BTreeMap;

use noa_code_core::{Block, Message, Role};
use serde_json::Value;

use crate::{mcp, settings, tui};

#[derive(Default)]
pub(crate) struct ExtensionUsage<'a> {
    pub(super) skills: BTreeMap<&'a str, usize>,
    pub(super) mcp_tools: BTreeMap<&'a str, usize>,
}

enum Invocation<'a> {
    Skill(&'a str),
    Mcp(&'a str),
}

impl<'a> ExtensionUsage<'a> {
    pub(crate) fn from_history(history: &'a [Message]) -> Self {
        let mut usage = Self::default();
        let mut calls = BTreeMap::new();
        for message in history {
            for block in &message.blocks {
                match (message.role, block) {
                    (Role::User, Block::Text(text)) => {
                        for name in tui::expanded_skill_names(text) {
                            *usage.skills.entry(name).or_default() += 1;
                        }
                    }
                    (Role::Assistant, Block::ToolCall { id, name, input }) => {
                        if let Some(skill) = model_skill_call(name, input) {
                            calls.insert(id.as_str(), Invocation::Skill(skill));
                        } else if name.starts_with("mcp__") {
                            calls.insert(id.as_str(), Invocation::Mcp(name));
                        }
                    }
                    (
                        Role::User,
                        Block::ToolResult {
                            call_id, is_error, ..
                        },
                    ) => match calls.remove(call_id.as_str()).filter(|_| !is_error) {
                        Some(Invocation::Skill(skill)) => {
                            *usage.skills.entry(skill).or_default() += 1
                        }
                        Some(Invocation::Mcp(tool)) => {
                            *usage.mcp_tools.entry(tool).or_default() += 1
                        }
                        None => {}
                    },
                    _ => {}
                }
            }
        }
        usage
    }

    pub(crate) fn skills_report(&self, listing: Vec<(String, usize)>) -> String {
        let mut lines = listing
            .into_iter()
            .map(|(name, bytes)| {
                let calls = self.skills.get(name.as_str()).copied().unwrap_or_default();
                (name, bytes, calls)
            })
            .collect::<Vec<_>>();
        lines.sort_by_key(|(_, bytes, calls)| (*calls != 0, std::cmp::Reverse(*bytes)));
        let mut report = vec!["Skill usage in this conversation".to_owned()];
        if lines.is_empty() {
            report.push("No model-visible skills are listed.".into());
        }
        report.extend(lines.into_iter().map(|(name, bytes, calls)| {
            let name = tui::safe_text(&name);
            let tokens = crate::context_view::estimate(bytes);
            let invocation = if calls == 1 {
                "invocation"
            } else {
                "invocations"
            };
            format!("  {name} · {calls} {invocation} · about {tokens} tokens per listing")
        }));
        report.join("\n")
    }

    pub(crate) fn extensions_report(
        &self,
        mcp: &mcp::Connections,
        directories: &settings::DirectorySettings,
        plugins: &[Value],
        plugin_errors: usize,
    ) -> String {
        let mut lines = vec!["Extensions in this session".into()];
        let mut events = BTreeMap::<_, usize>::new();
        for hook in directories
            .hook_catalog()
            .into_iter()
            .filter(|hook| hook.hook.enabled())
        {
            *events.entry(hook.event).or_default() += 1;
        }
        let active: usize = events.values().sum();
        lines.push(format!("  Active hooks: {active}"));
        lines.extend(
            events
                .into_iter()
                .map(|(event, count)| format!("    {event} · {count}")),
        );
        let mut timings: Vec<_> = directories.hook_timings().into_iter().collect();
        if !timings.is_empty() {
            lines.push("  Observed hook times in this process:".into());
            timings.sort_by_key(|(_, timing)| std::cmp::Reverse(timing.longest));
            lines.extend(timings.into_iter().map(|(event, timing)| {
                format!(
                    "    {event} · {} finished · longest {} ms",
                    timing.completed,
                    timing.longest.as_millis()
                )
            }));
        }
        lines.push(format!(
            "  Loaded plugins: {} · load errors: {plugin_errors}",
            plugins.len()
        ));
        lines.extend(
            plugins
                .iter()
                .filter_map(|plugin| plugin["name"].as_str())
                .map(|name| format!("    {}", tui::safe_text(name))),
        );
        let servers = mcp.diagnostic_usage(&self.mcp_tools);
        lines.push(format!("  MCP servers: {}", servers.len()));
        lines.extend(servers.into_iter().map(|(name, state, calls)| {
            format!(
                "    {} · {state} · {calls} calls in this conversation",
                tui::safe_text(&name)
            )
        }));
        lines.join("\n")
    }
}

pub(crate) fn model_skill_call<'a>(tool: &str, input: &'a Value) -> Option<&'a str> {
    match tool {
        "Skill" => input["skill"].as_str(),
        "project_context" => input["name"].as_str()?.strip_prefix("skill:"),
        _ => None,
    }
}
