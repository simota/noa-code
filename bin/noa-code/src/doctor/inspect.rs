use std::path::Path;

use noa_code_tools::{ClaudePermissionMode, FilePermissions, mcp::StdioConfig};
use serde_json::{Map, Value};

use crate::{settings, tui};

pub(super) fn inspect_settings(
    source: &str,
    value: &Map<String, Value>,
    cwd: &Path,
    root: Option<&Path>,
    directory: Option<&Path>,
    issues: &mut Vec<String>,
) {
    if value.get("model").is_some_and(|model| !model.is_string()) {
        issues.push(format!("{source} · model: expected a string"));
    }
    match value.get("permissions") {
        Some(Value::Object(permissions)) => inspect_permissions(source, permissions, issues),
        Some(_) => issues.push(format!("{source} · permissions: expected an object")),
        None => {}
    }
    if let Err(error) = FilePermissions::compile_with_workspace_grants(
        cwd,
        directory.filter(|_| root.is_none()).unwrap_or(cwd),
        root.is_some(),
        value,
        &Map::new(),
        true,
    ) {
        issues.push(format!("{source} · permissions or sandbox: {error}"));
    }
    match value.get("hooks") {
        Some(Value::Object(hooks)) => {
            for (event, groups) in hooks {
                let event_label = tui::safe_text(event);
                if !settings::DirectorySettings::hook_events().any(|known| known == event) {
                    issues.push(format!(
                        "{source} · hooks.{event_label}: unknown hook event"
                    ));
                } else if groups.as_array().is_none_or(|groups| {
                    groups
                        .iter()
                        .any(|group| group.get("hooks").is_none_or(|hooks| !hooks.is_array()))
                }) {
                    issues.push(format!(
                        "{source} · hooks.{event_label}: expected an array of hook groups"
                    ));
                }
            }
        }
        Some(_) => issues.push(format!("{source} · hooks: expected an object")),
        None => {}
    }
}

fn inspect_permissions(source: &str, permissions: &Map<String, Value>, issues: &mut Vec<String>) {
    if let Some(mode) = permissions.get("defaultMode")
        && mode
            .as_str()
            .is_none_or(|mode| mode.parse::<ClaudePermissionMode>().is_err())
    {
        issues.push(format!(
            "{source} · permissions.defaultMode: invalid permission mode"
        ));
    }
    for field in ["allow", "ask", "deny", "additionalDirectories"] {
        let Some(rules) = permissions.get(field) else {
            continue;
        };
        let Some(rules) = rules.as_array() else {
            issues.push(format!("{source} · permissions.{field}: expected an array"));
            continue;
        };
        for (index, rule) in rules.iter().enumerate() {
            let problem = match rule.as_str().map(str::trim) {
                None => "expected a string",
                Some(rule) if field != "additionalDirectories" && malformed_rule(rule) => {
                    "expected Tool or Tool(pattern)"
                }
                Some(_) => continue,
            };
            issues.push(format!(
                "{source} · permissions.{field}[{index}]: {problem}"
            ));
        }
    }
}

fn malformed_rule(rule: &str) -> bool {
    let tool = rule.split_once('(').map_or(rule, |(tool, _)| tool.trim());
    tool.is_empty() || tool.contains(')') || (rule.contains('(') && !rule.ends_with(')'))
}

pub(super) fn inspect_mcp(source: &str, definitions: Option<&Value>, issues: &mut Vec<String>) {
    let Some(definitions) = definitions else {
        return;
    };
    let Some(definitions) = definitions.as_object() else {
        issues.push(format!("{source} · mcpServers: expected an object"));
        return;
    };
    for (name, value) in definitions {
        let problem = match value.get("type") {
            kind if kind.is_none_or(|kind| kind == "stdio") => {
                if serde_json::from_value::<StdioConfig>(value.clone())
                    .is_ok_and(|config| !config.command.trim().is_empty())
                {
                    continue;
                }
                "expected a command and optional string arguments and environment"
            }
            Some(Value::String(kind)) if matches!(kind.as_str(), "http" | "sse") => {
                if value
                    .get("url")
                    .and_then(Value::as_str)
                    .is_some_and(|url| !url.trim().is_empty())
                    && value.get("headers").is_none_or(|headers| {
                        headers
                            .as_object()
                            .is_some_and(|headers| headers.values().all(Value::is_string))
                    })
                {
                    continue;
                }
                "expected a URL and optional string headers"
            }
            _ => "unsupported transport; expected stdio, http, or sse",
        };
        issues.push(format!(
            "{source} · mcpServers.{}: {problem}",
            tui::safe_text(name)
        ));
    }
}
