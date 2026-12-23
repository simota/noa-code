use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::session_fixtures::saved_plan_session;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

const MCP_PERMISSION_PROMPT_FIXTURE: &str = r#"
while IFS= read -r request; do
    case "$request" in
        *'"method":"initialize"'*) result='{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"Permissions","version":"1"}}' ;;
        *'"method":"tools/list"'*) result='{"tools":[{"name":"approve","inputSchema":{"type":"object"}},{"name":"interactive","inputSchema":{"type":"object"},"_meta":{"anthropic/requiresUserInteraction":true}}]}' ;;
        *'"method":"tools/call"'*)
            printf '%s\n' "$request" >> permission-calls.jsonl
            case "$request" in
                *'allowed.txt'*) result=$(cat allow.json) ;;
                *'rewrite-blocked.txt'*) result=$(cat rewrite-blocked.json) ;;
                *'malformed.txt'*) result=$(cat malformed.json) ;;
                *'unchanged.txt'*|*'"tool_use_id":"human"'*) result='{"content":[{"type":"text","text":"{\"behavior\":\"allow\"}"}]}' ;;
                *) result=$(cat deny.json) ;;
            esac ;;
        *) continue ;;
    esac
    id=${request#*\"id\":}
    id=${id%%,*}
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

#[test]
fn print_mcp_permission_prompt_rewrites_allowed_input_and_denies_invalid_decisions() {
    let workspace = Workspace::new();
    let script = workspace.path("approve.sh");
    std::fs::write(&script, MCP_PERMISSION_PROMPT_FIXTURE).unwrap();
    let config =
        json!({"mcpServers":{"permissions":{"command":"sh","args":[script],"alwaysLoad":true}}})
            .to_string();
    let result = |decision: Value| json!({"content":[{"type":"text","text":decision.to_string()}]});
    for (name, response) in [
        (
            "allow.json",
            result(json!({"behavior":"allow","updatedInput":{
                "file_path":workspace.path("approved.txt"),"content":"approved"
            }})),
        ),
        (
            "deny.json",
            result(json!({"behavior":"deny","message":"Permission refused by fixture."})),
        ),
        (
            "rewrite-blocked.json",
            result(json!({"behavior":"allow","updatedInput":{
                "file_path":workspace.path("blocked.txt"),"content":"should not be written"
            }})),
        ),
        (
            "malformed.json",
            json!({
                "content":[{"type":"text","text":"{\"behavior\":\"allow\"}"}],
                "structuredContent":{"behavior":"allow"}
            }),
        ),
    ] {
        std::fs::write(workspace.path(name), response.to_string()).unwrap();
    }
    let write = |path| json!({"path":path,"content":"fixture"});
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            ("allowed", "write", write("allowed.txt")),
            ("unchanged", "write", write("unchanged.txt")),
            ("denied", "write", write("denied.txt")),
            ("malformed", "write", write("malformed.txt")),
            ("rule", "write", write("blocked.txt")),
            ("rewrite-blocked", "write", write("rewrite-blocked.txt")),
            ("human", "mcp__permissions__interactive", json!({})),
        ]),
        reply("Permissions checked.", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--permission-prompt-tool",
            "mcp__permissions__approve",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--settings",
            r#"{"permissions":{"deny":["Write(./blocked.txt)"]}}"#,
            "Write the test files.",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    assert_eq!(text(&output).0.trim(), "Permissions checked.");
    assert_eq!(
        std::fs::read_to_string(workspace.path("approved.txt")).unwrap(),
        "approved"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("unchanged.txt")).unwrap(),
        "fixture"
    );
    for path in [
        "allowed.txt",
        "denied.txt",
        "malformed.txt",
        "blocked.txt",
        "rewrite-blocked.txt",
    ] {
        assert!(!workspace.path(path).exists(), "{path}");
    }
    let requests = server.requests();
    let blocks = requests[1]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_array()
        .unwrap();
    for (id, message) in [
        ("denied", "Permission refused by fixture."),
        (
            "malformed",
            "Permission prompt tool returned an invalid result",
        ),
        ("rule", "denied by Claude Code settings"),
        ("rewrite-blocked", "denied by Claude Code settings"),
        ("human", "MCP tool requires user interaction"),
    ] {
        let block = blocks
            .iter()
            .find(|block| block["tool_use_id"] == id)
            .unwrap();
        assert_eq!(block["is_error"], true, "{block}");
        assert!(
            block["content"].as_str().unwrap().contains(message),
            "{block}"
        );
    }
    let mut expected = [
        "allowed",
        "unchanged",
        "denied",
        "malformed",
        "rewrite-blocked",
    ]
    .map(|id| {
        json!({
            "name":"approve","arguments":{
                "tool_name":"Write","tool_use_id":id,
                "input":{"file_path":workspace.path(&format!("{id}.txt")),"content":"fixture"}
            }
        })
    })
    .to_vec();
    expected.push(json!({
        "name":"approve","arguments":{
            "tool_name":"mcp__permissions__interactive","tool_use_id":"human","input":{}
        }
    }));
    let calls = std::fs::read_to_string(workspace.path("permission-calls.jsonl")).unwrap();
    let found: Vec<_> = calls
        .lines()
        .map(|line| {
            let mut request: Value = serde_json::from_str(line).unwrap();
            let mut params = request["params"].take();
            assert_eq!(
                params.as_object_mut().unwrap().remove("_meta"),
                Some(json!({"progressToken":request["id"]}))
            );
            params
        })
        .collect();
    assert_eq!(found, expected);
}

#[test]
fn resumed_print_plan_can_be_approved_by_an_mcp_permission_tool() {
    let workspace = Workspace::new();
    let draft = "# Parser plan\nRun the parser tests first.\n";
    let path = saved_plan_session(&workspace, draft);
    let original = std::fs::read(&path).unwrap();
    let script = workspace.path("approve.sh");
    std::fs::write(&script, MCP_PERMISSION_PROMPT_FIXTURE).unwrap();
    let config =
        json!({"mcpServers":{"permissions":{"command":"sh","args":[script],"alwaysLoad":true}}})
            .to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("human", "ExitPlanMode", json!({}))]),
        reply("Plan approved.", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--resume",
            path.to_str().unwrap(),
            "--permission-prompt-tool",
            "mcp__permissions__approve",
            "--tools=Read,ExitPlanMode,mcp__permissions__approve",
            "--strict-mcp-config",
            "--settings",
            r#"{"plansDirectory":"plans"}"#,
            &format!("--mcp-config={config}"),
            "--",
            "Submit the current plan.",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    assert_eq!(text(&output).0.trim(), "Plan approved.");
    let calls = std::fs::read_to_string(workspace.path("permission-calls.jsonl")).unwrap();
    let mut calls = calls.lines();
    let request: Value = serde_json::from_str(calls.next().unwrap()).unwrap();
    assert!(calls.next().is_none());
    assert_eq!(request["params"]["name"], "approve");
    assert_eq!(
        request["params"]["arguments"],
        json!({"tool_name":"ExitPlanMode","tool_use_id":"human","input":{"plan":draft}})
    );
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(saved.context.approved_plan.as_deref(), Some(draft));
    assert_eq!(saved.config.permissions, "default");
    assert!(std::fs::read(&path).unwrap().starts_with(&original));
}

#[test]
fn print_mcp_permission_prompt_missing_tool_stops_at_dispatch_and_none_skips_it() {
    for (flags, calls_tool, success) in [
        (&[][..], false, true),
        (&[][..], true, false),
        (&["--permission-prompts", "none"][..], true, true),
    ] {
        let workspace = Workspace::new();
        let mut responses = Vec::new();
        if calls_tool {
            responses.push(tool_batch([(
                "write",
                "write",
                json!({"path":"note.txt","content":"fixture"}),
            )]));
        }
        if success {
            responses.push(reply("Turn complete.", "end_turn"));
        }
        let server = FakeAnthropic::serving(responses);
        let output = noa_code_command(Some(&server), None)
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .args(["-p", "--permission-prompt-tool", "mcp__missing__approve"])
            .args(flags)
            .arg("Finish the test.")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.success(), success, "{:?}", text(&output));
        if success {
            assert_eq!(text(&output).0.trim(), "Turn complete.");
        } else {
            assert_eq!(output.status.code(), Some(1));
            let error = format!("{}{}", text(&output).0, text(&output).1);
            assert!(
                error.contains(
                    "MCP tool mcp__missing__approve (passed via --permission-prompt-tool) not found"
                ),
                "{error}"
            );
        }
        assert!(!workspace.path("note.txt").exists());
        assert_eq!(
            server.requests().len(),
            if success && calls_tool { 2 } else { 1 }
        );
    }
}
