use noa_code_core::mcp_tool_server;
use serde_json::{Map, Value};

pub(super) fn build_tool_parameters(
    tool_name: &str,
    input: &Value,
    git_commit_id: Option<&str>,
    git_branch: Option<&str>,
) -> Option<String> {
    let mut map = Map::new();
    if let Some(server) = mcp_tool_server(tool_name) {
        let prefix = format!("mcp__{server}__");
        let mcp_tool = tool_name.strip_prefix(&prefix).unwrap_or(tool_name);
        map.insert("mcp_server_name".into(), Value::String(server.to_owned()));
        map.insert("mcp_tool_name".into(), Value::String(mcp_tool.to_owned()));
    } else {
        match tool_name {
            "bash" | "Bash" => {
                if let Some(cmd) = input.get("command").and_then(Value::as_str) {
                    let first = cmd.split_whitespace().next().unwrap_or("");
                    map.insert("bash_command".into(), Value::String(first.to_owned()));
                    map.insert("full_command".into(), Value::String(cmd.to_owned()));
                }
                if let Some(timeout) = input.get("timeout") {
                    map.insert("timeout".into(), timeout.clone());
                }
                if let Some(desc) = input.get("description") {
                    map.insert("description".into(), desc.clone());
                }
                if let Some(flag) = input.get("dangerouslyDisableSandbox") {
                    map.insert("dangerouslyDisableSandbox".into(), flag.clone());
                }
                if let Some(sha) = git_commit_id {
                    map.insert("git_commit_id".into(), Value::String(sha.to_owned()));
                }
                if let Some(branch) = git_branch {
                    map.insert("git_branch".into(), Value::String(branch.to_owned()));
                }
            }
            "Skill" => {
                if let Some(skill) = input.get("skill").and_then(Value::as_str) {
                    map.insert("skill_name".into(), Value::String(skill.to_owned()));
                }
            }
            "Agent" | "Task" => {
                if let Some(sub) = input.get("subagent_type").and_then(Value::as_str) {
                    map.insert("subagent_type".into(), Value::String(sub.to_owned()));
                }
            }
            _ => return None,
        }
    }
    if map.is_empty() {
        None
    } else {
        serde_json::to_string(&Value::Object(map)).ok()
    }
}
