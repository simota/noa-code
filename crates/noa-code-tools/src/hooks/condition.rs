use std::path::Path;

use regex::RegexBuilder;
use serde_json::Value;

use crate::permissions::{permission_path_matches, rule_parts};

pub(super) mod shell;

pub(super) fn matches(rule: &str, tool: &str, input: &Value, cwd: &Path, source: &Path) -> bool {
    let (tool_pattern, argument) = rule_parts(rule);
    if !glob_matches(tool_pattern, tool, false) {
        return false;
    }
    let Some(pattern) = argument.map(str::trim) else {
        return true;
    };
    if pattern.is_empty() {
        return false;
    }
    match tool {
        "Bash" | "Monitor" | "PowerShell" => input["command"]
            .as_str()
            .is_some_and(|command| shell::matches(pattern, command, tool == "PowerShell")),
        "Read" | "Edit" | "Write" | "NotebookEdit" => ["path", "file_path", "notebook_path"]
            .into_iter()
            .find_map(|key| input[key].as_str())
            .is_some_and(|path| permission_path_matches(cwd, source, pattern, Path::new(path))),
        "Grep" | "Glob" => input["pattern"]
            .as_str()
            .is_some_and(|value| glob_matches(pattern, value, false)),
        _ => false,
    }
}

fn glob_matches(pattern: &str, value: &str, case_insensitive: bool) -> bool {
    if !pattern.contains('*') {
        return if case_insensitive {
            pattern.eq_ignore_ascii_case(value)
        } else {
            pattern == value
        };
    }
    let expression = pattern
        .split('*')
        .map(regex::escape)
        .collect::<Vec<_>>()
        .join(".*");
    RegexBuilder::new(&format!(r"\A{expression}\z"))
        .case_insensitive(case_insensitive)
        .dot_matches_new_line(true)
        .build()
        .is_ok_and(|regex| regex.is_match(value))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::matches;

    #[test]
    fn file_conditions_use_the_working_directory_or_the_settings_directory() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = workspace.path().join("project");
        let source = workspace.path().join("settings");
        for (rule, tool, path, expected) in [
            ("Write(src/**)", "Write", cwd.join("src/main.rs"), true),
            (
                "Write(src/**)",
                "Write",
                cwd.join("vendor/src/main.rs"),
                false,
            ),
            (
                "Write(**/src/**)",
                "Write",
                cwd.join("vendor/src/main.rs"),
                true,
            ),
            ("Write(/src/**)", "Write", source.join("src/main.rs"), true),
            ("Write(/src/**)", "Write", cwd.join("src/main.rs"), false),
            (
                "Read(./local.txt)",
                "Read",
                cwd.join("dir/../local.txt"),
                true,
            ),
            ("Read(./local.txt)", "Edit", cwd.join("local.txt"), false),
        ] {
            assert_eq!(
                matches(rule, tool, &json!({"path":path}), &cwd, &source),
                expected,
                "{rule} / {tool} / {path:?}"
            );
        }
    }

    #[test]
    fn search_conditions_match_the_pattern_argument_and_name_only_rules_match_mcp() {
        let cwd = std::path::Path::new("/");
        let input = json!({"pattern":"TODO", "path":"docs"});
        assert!(matches("Grep(TOD*)", "Grep", &input, cwd, cwd));
        assert!(!matches("Grep(docs)", "Grep", &input, cwd, cwd));
        assert!(matches(
            "mcp__docs__search",
            "mcp__docs__search",
            &input,
            cwd,
            cwd
        ));
        assert!(!matches(
            "mcp__docs__search(TODO)",
            "mcp__docs__search",
            &input,
            cwd,
            cwd
        ));
    }
}
