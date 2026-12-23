use std::path::Path;

use noa_code_core::{Block, Message};
use noa_code_tools::AskUserQuestion;
use serde_json::{Value, json};

use crate::print_output::canonical_tool;

pub(super) fn extract_tool_file_path<'a>(tool_name: &str, input: &'a Value) -> Option<&'a str> {
    if !matches!(
        tool_name,
        "read" | "Read" | "edit" | "Edit" | "write" | "Write" | "NotebookEdit"
    ) {
        return None;
    }
    input
        .get("path")
        .or_else(|| input.get("file_path"))
        .or_else(|| input.get("notebook_path"))
        .and_then(Value::as_str)
}

pub(crate) fn deferred_tool_use(history: &[Message], cwd: &Path) -> Option<Value> {
    history.iter().rev().find_map(|message| {
        message
            .blocks
            .iter()
            .find_map(|block| deferred_call_payload(block, cwd))
    })
}

pub(crate) fn deferred_call_payload(block: &Block, cwd: &Path) -> Option<Value> {
    let Block::ToolCall { id, name, input } = block else {
        return None;
    };
    let name = canonical_tool(name);
    let input = if name == AskUserQuestion::NAME && input.get("questions").is_some() {
        AskUserQuestion::question_input(input.clone()).ok()?
    } else {
        sdk_tool_input(name, input, cwd)
    };
    Some(json!({"id":id, "name":name, "input":input}))
}

pub(super) fn sdk_tool_input(name: &str, original: &Value, cwd: &Path) -> Value {
    let mut input = original.clone();
    if let Some(fields) = input.as_object_mut() {
        if matches!(name, "Read" | "Write" | "Edit")
            && let Some(path) = fields.remove("path")
        {
            let path = path
                .as_str()
                .map_or(path.clone(), |path| json!(cwd.join(path).to_string_lossy()));
            fields.insert("file_path".into(), path);
        }
        if name == "Edit" {
            for (native, sdk) in [("old", "old_string"), ("new", "new_string")] {
                if let Some(text) = fields.remove(native) {
                    fields.insert(sdk.into(), text);
                }
            }
        }
        if name == "NotebookEdit"
            && let Some(path) = fields.get_mut("notebook_path")
            && let Some(value) = path.as_str()
        {
            *path = json!(cwd.join(value).to_string_lossy());
        }
        if name == "Bash"
            && let Some(timeout) = fields.remove("timeout_secs")
        {
            let timeout = timeout.as_u64().map_or(timeout.clone(), |seconds| {
                json!(seconds.saturating_mul(1000))
            });
            fields.insert("timeout".into(), timeout);
        }
    }
    input
}

pub(super) fn harness_tool_input(name: &str, mut input: Value, cwd: &Path) -> Value {
    if let Some(fields) = input.as_object_mut() {
        if matches!(name, "Read" | "Write" | "Edit")
            && let Some(path) = fields.remove("file_path")
        {
            let path = path.as_str().map_or(path.clone(), |path| {
                let path = Path::new(path);
                let path = path
                    .strip_prefix("~")
                    .ok()
                    .and_then(|relative| std::env::home_dir().map(|home| home.join(relative)))
                    .unwrap_or_else(|| cwd.join(path));
                json!(path.to_string_lossy())
            });
            fields.insert("path".into(), path);
        }
        if name == "Edit" {
            for (native, sdk) in [("old", "old_string"), ("new", "new_string")] {
                if let Some(text) = fields.remove(sdk) {
                    fields.insert(native.into(), text);
                }
            }
        }
        if name == "Bash" {
            if let Some(timeout) = fields.remove("timeout") {
                let timeout = timeout
                    .as_u64()
                    .map_or(timeout.clone(), |millis| json!(millis.div_ceil(1000)));
                fields.insert("timeout_secs".into(), timeout);
            }
            fields.remove("description");
            if fields.get("run_in_background") == Some(&Value::Bool(false)) {
                fields.remove("run_in_background");
            }
        }
    }
    input
}
