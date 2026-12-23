use crate::support::messages::initialize;
use crate::support::messages::rpc;
use crate::support::messages::tools;
use crate::support::server::Request;
use crate::support::server::accept;
use crate::support::server::respond;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

#[test]
fn streamable_http_retries_only_marked_tools_after_an_unanswered_call() {
    for safe_to_repeat in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let open = |session| {
                let (request, socket) = accept(&listener);
                assert_eq!(request.body["method"], "initialize");
                assert!(!request.headers.contains_key("mcp-session-id"));
                respond(
                    socket,
                    "200 OK",
                    &format!("Content-Type: application/json\r\nMcp-Session-Id: {session}\r\n"),
                    &rpc(&request.body["id"], initialize("2025-06-18")),
                );
                let (request, socket) = accept(&listener);
                assert_eq!(request.body["method"], "notifications/initialized");
                assert_eq!(request.headers["mcp-session-id"], session);
                respond(socket, "202 Accepted", "", "");
                let (request, socket) = accept(&listener);
                assert_eq!(request.body["method"], "tools/list");
                assert_eq!(request.headers["mcp-session-id"], session);
                let mut entries = tools();
                if safe_to_repeat {
                    entries["tools"][0]["annotations"] = json!({"idempotentHint":true});
                }
                respond(
                    socket,
                    "200 OK",
                    "Content-Type: application/json\r\n",
                    &rpc(&request.body["id"], entries),
                );
            };
            let call = |session| {
                let (request, socket) = accept(&listener);
                assert_eq!(request.body["method"], "tools/call");
                assert_eq!(request.headers["mcp-session-id"], session);
                assert_eq!(request.body["params"]["name"], "remote_lookup");
                assert_eq!(
                    request.body["params"]["arguments"],
                    json!({"query":"same record"})
                );
                (request, socket)
            };
            open("first-session");
            let (_, socket) = call("first-session");
            respond(
                socket,
                "200 OK",
                "Content-Type: text/event-stream\r\n",
                ": response ended\n\n",
            );
            if safe_to_repeat {
                open("new-session");
                let (request, socket) = call("new-session");
                let result =
                    json!({"content":[{"type":"text","text":"received on the new session"}]});
                respond(
                    socket,
                    "200 OK",
                    "Content-Type: application/json\r\n",
                    &rpc(&request.body["id"], result),
                );
            }
        });
        let workspace = noa_code_tools::tempdir().unwrap();
        let config = json!({"mcpServers":{"remote":{"type":"http","url":format!("{base}/mcp")}}});
        let mut child = Command::new(env!("CARGO_BIN_EXE_noa-code"))
            .env_remove("NOA_RESULT")
            .env_remove("NOA_BIN")
            .env("CLAUDE_CONFIG_DIR", "/dev/null")
            .env("XDG_STATE_HOME", workspace.path())
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("MCP_PROTOCOL_NEGOTIATION", "legacy")
            .env("MCP_TIMEOUT", "5000")
            .env("MCP_TOOL_TIMEOUT", "5000")
            .current_dir(workspace.path())
            .args([
                "-p",
                "--input-format=stream-json",
                "--output-format=stream-json",
                "--verbose",
                "--no-session-persistence",
                "--setting-sources=",
                "--strict-mcp-config",
                "--mcp-config",
                &config.to_string(),
                "--allowedTools=mcp__remote__remote_lookup",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let (send, events) = mpsc::channel();
        let output = child.stdout.take().unwrap();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                send.send(serde_json::from_str::<Value>(&line.unwrap()).unwrap())
                    .unwrap();
            }
        });
        writeln!(
            input,
            "{}",
            json!({"type":"control_request","request_id":"init","request":{"subtype":"initialize"}})
        )
        .unwrap();
        let next = || events.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(next()["response"]["subtype"], "success");
        writeln!(input, "{}", json!({"type":"control_request","request_id":"call","request":{
            "subtype":"mcp_call","tool":"mcp__remote__remote_lookup","arguments":{"query":"same record"}
        }})).unwrap();
        let event = next();
        let response = &event["response"];
        assert_eq!(response["request_id"], "call");
        if safe_to_repeat {
            assert_eq!(response["subtype"], "success", "{event}");
            assert_eq!(
                response["response"]["content"][0]["text"],
                "received on the new session"
            );
        } else {
            assert_eq!(response["subtype"], "error", "{event}");
            assert!(
                response["error"]
                    .as_str()
                    .unwrap()
                    .contains("The tool may have run"),
                "{event}"
            );
        }
        drop(input);
        assert!(child.wait().unwrap().success());
        reader.join().unwrap();
        server.join().unwrap();
    }
}

#[test]
fn streamable_http_runs_read_only_calls_on_one_session_and_retries_only_the_lost_call() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let model_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let model_base = format!("http://{}", model_listener.local_addr().unwrap());
    let model = std::thread::spawn(move || {
        let send = |socket, events: Vec<Value>| {
            let response: String = events
                .into_iter()
                .map(|event| format!("data: {event}\n\n"))
                .collect();
            respond(
                socket,
                "200 OK",
                "Content-Type: text/event-stream\r\n",
                &response,
            );
        };
        let (_, first) = accept(&model_listener);
        let mut events = vec![json!({"type":"message_start","message":{"usage":{}}})];
        for (index, key) in ["alpha", "beta"].into_iter().enumerate() {
            events.extend([
                json!({"type":"content_block_start","index":index,"content_block":{
                    "type":"tool_use","id":key,"name":"mcp__remote__remote_lookup","input":{}
                }}),
                json!({"type":"content_block_delta","index":index,"delta":{
                    "type":"input_json_delta","partial_json":json!({"query":key}).to_string()
                }}),
                json!({"type":"content_block_stop","index":index}),
            ]);
        }
        events.extend([
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
            json!({"type":"message_stop"}),
        ]);
        send(first, events);
        let (request, last) = accept(&model_listener);
        let results = request.body["messages"][2]["content"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["tool_use_id"], "alpha");
        assert_eq!(results[0]["content"], "alpha retried");
        assert_eq!(results[1]["tool_use_id"], "beta");
        assert_eq!(results[1]["content"], "beta completed");
        send(
            last,
            vec![
                json!({"type":"message_start","message":{"usage":{}}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Lookups completed."}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
                json!({"type":"message_stop"}),
            ],
        );
    });
    let server = std::thread::spawn(move || {
        let open = |session| {
            let (request, socket) = accept(&listener);
            assert_eq!(request.body["method"], "initialize");
            assert!(!request.headers.contains_key("mcp-session-id"));
            respond(
                socket,
                "200 OK",
                &format!("Content-Type: application/json\r\nMcp-Session-Id: {session}\r\n"),
                &rpc(&request.body["id"], initialize("2025-06-18")),
            );
            let (request, socket) = accept(&listener);
            assert_eq!(request.body["method"], "notifications/initialized");
            assert_eq!(request.headers["mcp-session-id"], session);
            respond(socket, "202 Accepted", "", "");
            let (request, socket) = accept(&listener);
            assert_eq!(request.body["method"], "tools/list");
            assert_eq!(request.headers["mcp-session-id"], session);
            let mut entries = tools();
            entries["tools"][0]["annotations"] = json!({"readOnlyHint":true});
            respond(
                socket,
                "200 OK",
                "Content-Type: application/json\r\n",
                &rpc(&request.body["id"], entries),
            );
        };
        let completed = |request: Request, socket, value| {
            let result = json!({"content":[{"type":"text","text":value}]});
            respond(
                socket,
                "200 OK",
                "Content-Type: application/json\r\n",
                &rpc(&request.body["id"], result),
            );
        };
        open("shared");
        let read = |session| {
            let (request, socket) = accept(&listener);
            assert_eq!(request.body["method"], "tools/call");
            assert_eq!(request.headers["mcp-session-id"], session);
            assert_eq!(request.body["params"]["name"], "remote_lookup");
            (request, socket)
        };
        let mut pending = BTreeMap::new();
        for _ in 0..2 {
            let (request, socket) = read("shared");
            let key = request.body["params"]["arguments"]["query"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(pending.insert(key, (request, socket)).is_none());
        }
        let (alpha, lost) = pending.remove("alpha").unwrap();
        let (beta, answered) = pending.remove("beta").unwrap();
        assert_ne!(alpha.body["id"], beta.body["id"]);
        completed(beta, answered, "beta completed");
        respond(
            lost,
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            ": connection closed\n\n",
        );
        open("reconnected");
        let (request, socket) = read("reconnected");
        assert_eq!(
            request.body["params"]["arguments"],
            alpha.body["params"]["arguments"]
        );
        completed(request, socket, "alpha retried");
    });
    let workspace = noa_code_tools::tempdir().unwrap();
    let config = json!({"mcpServers":{"remote":{"type":"http","url":format!("{base}/mcp")}}});
    let output = Command::new(env!("CARGO_BIN_EXE_noa-code"))
        .env_remove("NOA_RESULT")
        .env_remove("NOA_BIN")
        .env("CLAUDE_CONFIG_DIR", workspace.path())
        .env("XDG_STATE_HOME", workspace.path())
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", model_base)
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("MCP_CONNECTION_NONBLOCKING", "0")
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy")
        .env("MCP_TOOL_TIMEOUT", "5000")
        .current_dir(workspace.path())
        .args([
            "-p",
            "Run both lookups.",
            "--no-session-persistence",
            "--setting-sources=",
            "--strict-mcp-config",
            "--mcp-config",
            &config.to_string(),
            "--allowedTools=mcp__remote__remote_lookup",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "Lookups completed."
    );
    model.join().unwrap();
    server.join().unwrap();
}
