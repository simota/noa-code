use std::path::Path;

use noa_code_tools::hooks::CommandHook;
use serde_json::{Value, json};

pub(crate) const KEY: &str = "fileSuggestion";
const TIMEOUT_SECONDS: u64 = 5;
const LIMIT: usize = 15;

#[derive(PartialEq, Eq)]
pub(crate) struct FileSuggestion(CommandHook);

impl FileSuggestion {
    pub(crate) fn from_config(value: &Value) -> Option<Self> {
        if value["type"] != "command" {
            return None;
        }
        CommandHook::from_config(&json!({
            "type": "command",
            "command": value["command"],
            "timeout": TIMEOUT_SECONDS,
        }))
        .map(Self)
    }

    pub(crate) async fn suggest(&self, cwd: &Path, query: &str) -> Vec<String> {
        let input = json!({"query": query}).to_string();
        self.0
            .worktree_event(cwd, input.as_bytes())
            .await
            .map(|output| paths(&output))
            .unwrap_or_default()
    }

    pub(crate) fn suggest_now(&self, cwd: &Path, query: &str) -> Option<Vec<String>> {
        let handle = tokio::runtime::Handle::try_current().ok()?;
        if handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread {
            return None;
        }
        Some(tokio::task::block_in_place(|| {
            handle.block_on(self.suggest(cwd, query))
        }))
    }
}

fn paths(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(LIMIT)
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_command_entries_with_a_command_are_accepted() {
        assert!(FileSuggestion::from_config(&json!({"type":"command","command":"ls"})).is_some());
        assert!(FileSuggestion::from_config(&json!({"type":"http","command":"ls"})).is_none());
        assert!(FileSuggestion::from_config(&json!({"type":"command","command":" "})).is_none());
    }

    #[test]
    fn output_lines_become_at_most_fifteen_paths() {
        let output: String = (0..20).map(|index| format!("src/{index}.rs\n\n")).collect();
        let found = paths(&output);
        assert_eq!(found.len(), LIMIT);
        assert_eq!(found[0], "src/0.rs");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_command_reads_the_query_from_stdin_with_the_project_directory() {
        let dir = noa_code_tools::tempdir().unwrap();
        let suggestion = FileSuggestion::from_config(&json!({
            "type": "command",
            "command": "read -r input; printf '%s\\n%s\\n' \"$CLAUDE_PROJECT_DIR\" \"$input\"",
        }))
        .unwrap();
        let found = suggestion.suggest(dir.path(), "src/comp").await;
        assert_eq!(found[0], dir.path().to_string_lossy());
        assert_eq!(found[1], r#"{"query":"src/comp"}"#);
        let blocking = suggestion.suggest_now(dir.path(), "x").unwrap();
        assert_eq!(blocking[1], r#"{"query":"x"}"#);
    }
}
