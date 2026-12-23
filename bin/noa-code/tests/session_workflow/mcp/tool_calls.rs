use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn sdk_mcp_auto_background_delivers_results_and_can_stop_calls() {
    for stop in [false, true] {
        let workspace = Workspace::new();
        let script = workspace.path("server.sh");
        std::fs::write(
            &script,
            MCP_STDIO_FIXTURE.replace(
                r#"*'"method":"tools/call"'*) result='{"content":[{"type":"text","text":"fixture lookup result"}]}' ;;"#,
                r#"*'"method":"tools/call"'*)
            id=${request#*\"id\":}
            id=${id%%,*}
            printf '{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":%s,"progress":1,"message":"Reading record"}}\n' "$id"
            (
                while [ ! -f release ]; do sleep .02; done
                printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"fixture background result"},{"type":"resource_link","name":"Report","uri":"fixture:report"}]}}\n' "$id"
            ) &
            continue ;;
        *'"method":"notifications/cancelled"'*)
            printf '%s\n' "$request" > cancelled.json
            touch release
            continue ;;"#,
            ),
        )
        .unwrap();
        let config = json!({"mcpServers":{"fixture":{"command":"sh","args":[script]}}}).to_string();
        let server = FakeAnthropic::serving(vec![
            tool_batch([("lookup", "mcp__fixture__lookup", json!({"query":"record"}))]),
            reply("Continuing while the call runs.", "end_turn"),
            reply("The background call ended.", "end_turn"),
        ]);
        let child = noa_code_command(Some(&server), None)
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("CLAUDE_AUTO_BACKGROUND_TASKS", "1")
            .env("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS", "25")
            .env("XDG_STATE_HOME", &workspace.0)
            .current_dir(&workspace.0)
            .args([
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--allowedTools",
                "mcp__fixture__*",
                "--strict-mcp-config",
                "--mcp-config",
                &config,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stream = PrintStream::attach(child);
        stream
            .send(json!({"type":"user","message":{"role":"user","content":"Look up the record."}}));
        let mut id = None;
        let mut progress = None;
        let mut foreground_done = false;
        while !foreground_done || progress.is_none() {
            let event = stream.event();
            if event["subtype"] == "task_started" {
                assert_eq!(event["task_type"], "mcp_task");
                assert_eq!(event["tool_use_id"], "lookup");
                id = event["task_id"].as_str().map(str::to_owned);
            }
            if event["subtype"] == "task_progress" {
                assert_eq!(event["tool_use_id"], "lookup");
                assert_eq!(event["summary"], "Reading record");
                progress = event["task_id"].as_str().map(str::to_owned);
            }
            if event["type"] == "result" {
                assert_eq!(event["result"], "Continuing while the call runs.");
                foreground_done = true;
            }
        }
        let id = id.expect("background MCP task ID");
        assert_eq!(progress.as_deref(), Some(id.as_str()));
        assert!(!workspace.path("release").exists());
        if stop {
            stream.send(json!({"type":"control_request","request_id":"stop",
                "request":{"subtype":"stop_task","task_id":id}}));
        } else {
            std::fs::write(workspace.path("release"), "").unwrap();
        }
        let mut finished = false;
        let mut stop_reply = !stop;
        loop {
            let event = stream.event();
            if event["response"]["request_id"] == "stop" {
                assert_eq!(event["response"]["subtype"], "success", "{event}");
                stop_reply = true;
            }
            if event["subtype"] == "task_notification" {
                assert_eq!(event["task_id"], id);
                assert_eq!(event["task_type"], "mcp_task");
                assert_eq!(event["tool_use_id"], "lookup");
                assert_eq!(event["status"], if stop { "stopped" } else { "completed" });
                if stop {
                    assert!(event["resource_links"].is_null());
                } else {
                    assert_eq!(
                        event["resource_links"],
                        json!([{"name":"Report","uri":"fixture:report"}])
                    );
                }
                finished = true;
            }
            if event["type"] == "result" {
                assert_eq!(event["result"], "The background call ended.");
                break;
            }
        }
        assert!(finished && stop_reply);
        stream.finish();
        let requests = server.requests();
        let immediately = requests[1]["messages"][2]["content"][0]["content"]
            .as_str()
            .unwrap();
        assert!(immediately.contains(&id));
        let result = requests[2]["messages"].to_string();
        assert!(result.contains("task-notification"), "{result}");
        if stop {
            assert!(result.contains("No result will be delivered."), "{result}");
            assert!(!result.contains("fixture background result"));
            let cancellation = std::fs::read_to_string(workspace.path("cancelled.json")).unwrap();
            assert!(cancellation.contains(r#""method":"notifications/cancelled""#));
        } else {
            assert!(result.contains("fixture background result"), "{result}");
        }
    }
}

#[test]
fn mcp_tool_idle_timeout_resets_only_for_matching_progress() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        MCP_STDIO_FIXTURE.replace(
            r#"*'"method":"tools/call"'*) result='{"content":[{"type":"text","text":"fixture lookup result"}]}' ;;"#,
            r#"*'"method":"tools/call"'*)
            token=${request#*\"progressToken\":}
            token=${token%%\}*}
            for number in 1 2 3 4 5 6 7 8 9 10 11 12; do
                sleep 0.45
                case "$request" in
                    *'"query":"unrelated"'*) sent=$((token + 1000)) ;;
                    *) sent=$token ;;
                esac
                printf '{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":%s,"progress":%s}}\n' "$sent" "$number"
                if [ "$number" -eq 5 ] && [ "${request#*\"query\":\"deadline\"}" = "$request" ]; then
                    break
                fi
            done
            result='{"content":[{"type":"text","text":"fixture lookup result"}]}'
            ;;"#,
        ).replace(
            "        *) continue ;;",
            r#"        *'"method":"notifications/cancelled"'*) printf '%s\n' "$request" > cancelled.json; continue ;;
        *) continue ;;"#,
        ),
    )
    .unwrap();
    let config = json!({"mcpServers":{"fixture":{"command":"sh","args":[script]}}}).to_string();
    for (query, limit, expected) in [
        ("success", "9000", "fixture lookup result"),
        (
            "unrelated",
            "9000",
            "MCP tool call timed out waiting for a response or progress",
        ),
        ("deadline", "3000", "MCP tool call timed out"),
    ] {
        let mut replies = vec![tool_batch([(
            "lookup",
            "mcp__fixture__lookup",
            json!({"query":query}),
        )])];
        if query == "unrelated" {
            replies.push(tool_batch([(
                "again",
                "mcp__fixture__lookup",
                json!({"query":"success"}),
            )]));
        }
        replies.push(reply("Finished.", "end_turn"));
        let server = FakeAnthropic::serving(replies);
        let output = noa_code_command(Some(&server), None)
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", "1800")
            .env("MCP_TOOL_TIMEOUT", limit)
            .env("XDG_STATE_HOME", &workspace.0)
            .current_dir(&workspace.0)
            .args([
                "-p",
                "Look it up",
                "--allowedTools",
                "mcp__fixture__*",
                "--strict-mcp-config",
                "--mcp-config",
                &config,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{query}: {}", text(&output).1);
        let requests = server.requests();
        assert_eq!(
            requests[1]["messages"][2]["content"][0]["content"], expected,
            "{query}"
        );
        if query == "unrelated" {
            assert_eq!(
                requests[2]["messages"][4]["content"][0]["content"],
                "fixture lookup result"
            );
            let cancellation: Value = serde_json::from_str(
                &std::fs::read_to_string(workspace.path("cancelled.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(cancellation["params"]["requestId"], 3);
        }
    }
}

#[test]
fn tool_search_reports_failed_mcp_connections_to_the_model() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        r#"IFS= read -r request
printf '%s\n' '{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"fixture-private-response"}}'
"#,
    )
    .unwrap();
    let config = json!({"mcpServers":{
        "broken":{"command":"sh","args":[script]},
        "hidden":{"command":"sh","args":[script]}
    }})
    .to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("search", "ToolSearch", json!({"query":"+broken lookup"}))]),
        reply("The server could not connect.", "end_turn"),
    ]);
    let args = [
        "-p",
        "Find a lookup tool",
        "--cwd",
        workspace.0.to_str().unwrap(),
        "--mcp-config",
        &config,
        "--disallowedTools",
        "mcp__hidden__*",
    ];
    let output = noa_code(Some(&server), &args, "");
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    let description = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "ToolSearch")
        .unwrap()["description"]
        .as_str()
        .unwrap();
    let result = requests[1]["messages"][2]["content"][0]["content"]
        .as_str()
        .unwrap();
    for message in [description, result] {
        assert!(
            message.contains("broken: MCP server returned JSON-RPC error -32000"),
            "{message}"
        );
        assert!(!message.contains("hidden"), "{message}");
        assert!(!message.contains("fixture-private-response"), "{message}");
    }
    assert!(result.starts_with("No matching deferred tools found."));

    let server = FakeAnthropic::serving(vec![reply("No lookup tool is available.", "end_turn")]);
    let output = noa_code_command(Some(&server), None)
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("XDG_STATE_HOME", &workspace.0)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let request = server.requests()[0].to_string();
    assert!(!request.contains("ToolSearch"), "{request}");
    assert!(
        !request.contains("MCP server returned JSON-RPC error"),
        "{request}"
    );
}

#[test]
fn print_continues_after_an_overlong_tool_call_and_resumes_old_history() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    let bounded = "lookup_".repeat(28) + "data";
    let long = format!("{bounded}_unavailable");
    let gateway = FakeAnthropic::serving(vec![
        tool_batch([("long-call", long.as_str(), json!({"key":"fixture"}))]),
        reply("Continued after the tool error.", "end_turn"),
        reply("Resumed the saved conversation.", "end_turn"),
        reply("Compacted the saved conversation.", "end_turn"),
    ]);
    let run = |args: &[&str]| {
        let output = noa_code_command(Some(&gateway), None)
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .args(["-p", "--output-format", "json"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let result = run(&["Look up the fixture."]);
    assert_eq!(result["result"], "Continued after the tool error.");
    let id = result["session_id"].as_str().unwrap();
    let fresh =
        Session::read(&workspace.path(&format!("noa-code/sessions/{id}/print.jsonl"))).unwrap();
    assert!(fresh.messages.iter().flat_map(|message| &message.blocks).any(
        |block| matches!(block, Block::ToolCall { id, name, .. } if id == "long-call" && name == &bounded)
    ));

    let legacy = workspace.path("legacy-long-call.jsonl");
    let messages = [
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Look up the fixture.".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "long-call".into(),
                name: long.clone(),
                input: json!({"key":"fixture"}),
            }],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "long-call".into(),
                content: "Unknown tool in the old session.".into(),
                parts: Vec::new(),
                is_error: true,
            }],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Previous turn finished.".into())],
        },
    ];
    drop(
        Session::save(
            &legacy,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                effort: "medium".into(),
                permissions: "default".into(),
                compaction: true,
                system: "Fixture.".into(),
                agent: None,
            },
            &messages,
            Some(&StopReason::EndTurn),
        )
        .unwrap(),
    );
    let original = std::fs::read(&legacy).unwrap();
    let path = legacy.to_str().unwrap();
    let resumed = run(&["--resume", path, "Continue the old conversation."]);
    assert_eq!(resumed["result"], "Resumed the saved conversation.");
    assert!(
        Session::read(&legacy)
            .unwrap()
            .messages
            .starts_with(&messages)
    );
    let compacted = run(&["--resume", path, "/compact"]);
    assert_eq!(compacted["local_command"], "compact");
    assert!(std::fs::read(&legacy).unwrap().starts_with(&original));

    let requests = gateway.requests();
    assert_eq!(requests.len(), 4);
    for request in &requests[1..=2] {
        let blocks: Vec<_> = request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| message["content"].as_array().unwrap())
            .collect();
        assert!(blocks.contains(&&json!({
            "type":"tool_use","id":"long-call","name":bounded,"input":{"key":"fixture"}
        })));
        let result = blocks
            .iter()
            .find(|block| block["tool_use_id"] == "long-call")
            .unwrap();
        assert_eq!(result["is_error"], true);
        assert!(!request.to_string().contains(&long));
    }
}

#[test]
fn print_recovers_from_an_mcp_schema_rejection_and_keeps_long_names_available_to_the_sdk() {
    let workspace = Workspace::new();
    let script = workspace.path("schema-retry.py");
    let log = workspace.path("retry-debug.log");
    let prefix = "mcp__fixture__";
    let exact = "x".repeat(128 - prefix.len());
    let long = format!("{exact}x");
    let exact_name = format!("{prefix}{exact}");
    let long_name = format!("{prefix}{long}");
    std::fs::write(
        &script,
        r#"
import json
import sys

exact, long = sys.argv[1:]
for line in sys.stdin:
    request = json.loads(line)
    method = request["method"]
    if method == "initialize":
        result = {"protocolVersion":"2025-11-25","capabilities":{"tools":{}},
                  "serverInfo":{"name":"fixture","version":"1"}}
    elif method == "tools/list":
        result = {"tools":[{"name":"lookup","inputSchema":{"type":"object",
                   "properties":{"query":{"type":"string"}}}},
                   {"name":exact,"inputSchema":{"type":"object"}},
                   {"name":long,"inputSchema":{"type":"object"}}]}
    elif method == "tools/call":
        params = request["params"]
        result = {"content":[{"type":"text","text":json.dumps(params, sort_keys=True)}]}
    else:
        continue
    print(json.dumps({"jsonrpc":"2.0","id":request["id"],"result":result}),flush=True)
"#,
    )
    .unwrap();
    let config = json!({"mcpServers":{"fixture":{"command":"python3","args":[script,exact,long]}}})
        .to_string();
    let failure = "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"tools.0.custom.input_schema: JSON schema is invalid\"}}";
    let gateway = FakeAnthropic::serving(vec![
        failure.into(),
        tool_batch([(
            "retry",
            "mcp__fixture__lookup",
            json!({"query":"original argument"}),
        )]),
        failure.into(),
        reply("Lookup finished.", "end_turn"),
    ]);
    let args = [
        "--strict-mcp-config",
        "--mcp-config",
        &config,
        "--allowedTools=mcp__fixture__*",
        "--tools=mcp__fixture__*",
    ];
    let output = noa_code_command(Some(&gateway), None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy")
        .args(args)
        .args([
            "--debug-file",
            log.to_str().unwrap(),
            "-p",
            "Look up a record.",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(text(&output).0.contains("Lookup finished."));
    let requests = gateway.requests();
    assert_eq!(requests.len(), 4);
    for request in &requests {
        let names: Vec<_> = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["mcp__fixture__lookup", &exact_name]);
    }
    assert_eq!(
        requests[0]["tools"][0]["input_schema"]["properties"]["query"]["type"],
        "string"
    );
    for (attempt, retry) in [(0, 1), (2, 3)] {
        let mut original = requests[attempt].clone();
        original["tools"][0]["input_schema"] = json!({"type":"object","properties":{}});
        assert_eq!(requests[retry], original);
    }
    let results = requests[3]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_array()
        .unwrap();
    let details: Value = serde_json::from_str(results[0]["content"].as_str().unwrap()).unwrap();
    assert_eq!(details["name"], "lookup");
    assert_eq!(details["arguments"], json!({"query":"original argument"}));
    let debug = std::fs::read_to_string(log).unwrap();
    assert!(
        debug
            .lines()
            .any(|line| line.contains("API refused this tool's input schema")
                && line.contains("mcp__fixture__lookup"))
    );

    let mut stream =
        PrintStream::offline_with_env(&workspace, &args, &[("MCP_PROTOCOL_NEGOTIATION", "legacy")]);
    let status = stream.control("status", json!({"subtype":"mcp_status"}));
    let api_server = &status["response"]["mcpServers"][0];
    assert!(
        api_server["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == long_name)
    );
    let call = stream.control(
        "app-call",
        json!({"subtype":"mcp_call","tool":long_name,"arguments":{}}),
    );
    let details: Value =
        serde_json::from_str(call["response"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(details["name"], long);
    assert_eq!(details["arguments"], json!({}));
    stream.finish();
}

#[test]
fn a_gateway_that_rejects_tool_references_retries_with_local_tool_search() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_STDIO_FIXTURE).unwrap();
    let config = json!({"mcpServers":{"example":{"command":"sh","args":[script]}}}).to_string();
    let failure = "HTTP/1.1 422 Unprocessable Entity\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{\"error\":{\"message\":\"Unsupported tool search fields\"}}";
    let server = FakeAnthropic::serving(vec![
        failure.into(),
        tool_batch([(
            "search",
            "ToolSearch",
            json!({"query":"select:mcp__example__lookup"}),
        )]),
        failure.into(),
        tool_batch([("lookup", "mcp__example__lookup", json!({"query":"demo"}))]),
        reply("Lookup completed.", "end_turn"),
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "look it up",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--allowedTools=mcp__example__*",
            "--mcp-config",
            &config,
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    let lookup = |index: usize| {
        requests[index]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "mcp__example__lookup")
    };
    assert_eq!(lookup(0).unwrap()["defer_loading"], true);
    assert!(lookup(1).is_none());
    assert_eq!(
        requests[2]["messages"][2]["content"][0]["content"][0]["type"],
        "tool_reference"
    );
    assert!(lookup(3).unwrap()["defer_loading"].is_null());
    let content = requests[3]["messages"][2]["content"][0]["content"]
        .as_str()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(content).unwrap()["matches"],
        json!(["mcp__example__lookup"])
    );
    assert_eq!(
        requests[4]["messages"][4]["content"][0]["content"],
        "fixture lookup result"
    );
}
