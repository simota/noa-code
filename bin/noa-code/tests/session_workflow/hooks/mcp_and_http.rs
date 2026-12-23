use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn mcp_tool_hook_uses_event_arguments_and_skips_the_first_session_start() {
    let workspace = Workspace::new();
    let script = workspace.path("guard.sh");
    let calls = workspace.path("hook-calls.jsonl");
    let guard = MCP_STDIO_FIXTURE.replace(
        "\"text\":\"fixture lookup result\"",
        r#""text":"{\"decision\":\"block\",\"reason\":\"fixture MCP policy\",\"hookSpecificOutput\":{\"hookEventName\":\"UserPromptSubmit\",\"suppressOriginalPrompt\":true}}""#,
    )
    .replace(
        "result='{\"content\"",
        "printf '%s\\n' \"$request\" >> \"$1\"; result='{\"content\"",
    );
    std::fs::write(&script, guard).unwrap();
    let servers = json!({"mcpServers":{"fixture":{"command":"sh","args":[script,calls]}}});
    let hook = json!({
        "type":"mcp_tool","server":"fixture","tool":"lookup","onFailure":"block",
        "input":{"query":"${prompt}","event":"${hook_event_name}","nested":["session ${session_id}"],"empty":"${missing_field}"}
    });
    let settings = |permissions: Value| {
        json!({
            "permissions":permissions,
            "hooks":{
                "SessionStart":[{"hooks":[hook.clone()]}],
                "UserPromptSubmit":[{"hooks":[hook.clone()]}]
            }
        })
    };
    let prompt = "/mcp__unavailable__missing test";
    let run = |permissions| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .args([
                "-p",
                "--output-format",
                "json",
                "--no-session-persistence",
                "--mcp-config",
                &servers.to_string(),
                "--strict-mcp-config",
                "--settings",
                &settings(permissions).to_string(),
                "--",
                prompt,
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let output = run(json!({}));
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        result["result"],
        "UserPromptSubmit operation blocked by hook:\nfixture MCP policy"
    );
    assert_eq!(result["num_turns"], 0);
    let checked = std::fs::read_to_string(&calls).unwrap();
    let request: Value = serde_json::from_str(&checked).unwrap();
    assert_eq!(request["method"], "tools/call");
    assert_eq!(request["params"]["name"], "lookup");
    assert_eq!(
        request["params"]["arguments"],
        json!({
            "query":prompt,"event":"UserPromptSubmit",
            "nested":[format!("session {}", result["session_id"].as_str().unwrap())],
            "empty":""
        })
    );

    let denied = run(json!({"deny":["mcp__fixture__lookup"]}));
    let (stdout, stderr) = text(&denied);
    assert!(denied.status.success(), "{stdout}\n{stderr}");
    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert!(
        result["result"].as_str().unwrap().contains("onFailure is"),
        "{result}"
    );
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), checked);
}

#[test]
fn mcp_tool_hook_resolves_a_plugin_server_and_runs_after_sdk_clear() {
    let workspace = Workspace::new();
    let plugin = workspace.path("fixture-plugin");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"fixture"}"#,
    )
    .unwrap();
    let script = plugin.join("server.sh");
    let calls = workspace.path("clear-hook-calls.jsonl");
    std::fs::write(
        &script,
        MCP_STDIO_FIXTURE.replace(
            "result='{\"content\"",
            "printf '%s\\n' \"$request\" >> \"$1\"; result='{\"content\"",
        ),
    )
    .unwrap();
    let servers = json!({"guard":{"command":"sh","args":[script,calls]}});
    std::fs::write(plugin.join(".mcp.json"), servers.to_string()).unwrap();
    let settings = json!({"hooks":{"SessionStart":[{"hooks":[{
        "type":"mcp_tool","server":"plugin:fixture:guard","tool":"lookup","onFailure":"block",
        "input":{"query":"${source}","id":"${session_id}"}
    }]}]}})
    .to_string();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--plugin-dir",
            plugin.to_str().unwrap(),
            "--settings",
            &settings,
        ],
    );
    let response = stream.control("init", json!({"subtype":"initialize"}));
    assert_eq!(response["subtype"], "success");
    stream.send(json!({"type":"user","message":{"role":"user","content":"/context all"}}));
    let first = stream.until("result");
    assert_eq!(first["local_command"], "context");
    assert!(!calls.exists());
    stream.send(json!({"type":"user","message":{"role":"user","content":"/clear"}}));
    let cleared = stream.until("result");
    assert_eq!(cleared["local_command"], "clear");
    assert_ne!(cleared["session_id"], first["session_id"]);
    let request: Value = serde_json::from_str(&std::fs::read_to_string(&calls).unwrap()).unwrap();
    assert_eq!(request["params"]["name"], "lookup");
    assert_eq!(
        request["params"]["arguments"],
        json!({"query":"clear","id":cleared["session_id"]})
    );
    stream.finish();
}

#[test]
fn http_hook_posts_prompt_event_and_applies_the_servers_json_decision() {
    let workspace = Workspace::new();
    let reply = json!({
        "decision":"block","reason":"fixture HTTP policy","hookSpecificOutput":{
            "hookEventName":"UserPromptSubmit","suppressOriginalPrompt":true
        }
    })
    .to_string();
    let server = FakeAnthropic::serving(vec![format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    )]);
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"http","url":format!("{}/hook",server.base),"onFailure":"block","timeout":3
    }]}]}});
    let prompt = "A fixture prompt";
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--output-format",
            "json",
            "--settings",
            &settings.to_string(),
            prompt,
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["num_turns"], 0);
    assert_eq!(
        result["result"],
        "UserPromptSubmit operation blocked by hook:\nfixture HTTP policy"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["hook_event_name"], "UserPromptSubmit");
    assert_eq!(requests[0]["session_id"], result["session_id"]);
    assert_eq!(requests[0]["prompt"], prompt);
}

#[test]
fn http_prompt_hook_applies_failure_policy_only_to_allowed_urls() {
    let workspace = Workspace::new();
    let url = "http://127.0.0.1:9/guard";
    let prompt = "/mcp__unavailable__missing submitted arguments";
    let run = |urls: Value, on_failure: &str| {
        let settings = json!({"allowedHttpHookUrls":urls,"hooks":{"UserPromptSubmit":[{"hooks":[{
            "type":"http","url":url,"headers":{"Invalid Header":"value"},"onFailure":on_failure
        }]}]}});
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("XDG_STATE_HOME", &workspace.0)
            .args([
                "-p",
                "--output-format",
                "json",
                "--settings",
                &settings.to_string(),
                prompt,
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let response = run(json!(["http://127.0.0.1:*/guard"]), "block");
    let (stdout, stderr) = text(&response);
    assert!(response.status.success(), "{stdout}\n{stderr}");
    let value: Value = serde_json::from_str(&stdout).unwrap();
    let blocked = value["result"].as_str().unwrap();
    assert!(
        blocked.starts_with("UserPromptSubmit operation blocked by hook:"),
        "{blocked}"
    );
    assert!(
        blocked.contains("invalid HTTP hook header name"),
        "{blocked}"
    );

    for response in [run(json!([url]), "continue"), run(json!([]), "block")] {
        let (stdout, stderr) = text(&response);
        assert!(!response.status.success(), "{stdout}\n{stderr}");
        assert!(
            stderr.contains("Unknown or unavailable MCP prompt"),
            "{stderr}"
        );
    }
}
