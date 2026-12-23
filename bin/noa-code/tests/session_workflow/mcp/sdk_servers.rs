use super::support::MCP_SDK_UI_FIXTURE;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn sdk_mcp_discovers_host_servers_and_cancels_removed_connections() {
    let workspace = Workspace::new();
    let config = json!({"mcpServers":{"flag":{"type":"sdk","name":"from-sdk"}}}).to_string();
    let mut child = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            send.send(serde_json::from_str::<Value>(&line.unwrap()).unwrap())
                .unwrap();
        }
    });
    let write_frame = |input: &mut std::process::ChildStdin, frame: Value| {
        writeln!(input, "{frame}").unwrap();
    };
    let request = |input: &mut std::process::ChildStdin, id: &str, request: Value| {
        write_frame(
            input,
            json!({"type":"control_request","request_id":id,"request":request}),
        );
    };
    let read_frame = || receive.recv_timeout(Duration::from_secs(5)).unwrap();
    let host_reply = |input: &mut std::process::ChildStdin, call: &Value| {
        let message = &call["request"]["message"];
        let result = match message["method"].as_str().unwrap() {
            "initialize" => json!({
                "protocolVersion":message["params"]["protocolVersion"],
                "capabilities":{"tools":{},"resources":{},"prompts":{}},
                "serverInfo":{"name":"SDK fixture","version":"1"}
            }),
            "notifications/initialized" => json!({}),
            "tools/list" => json!({"tools":[{"name":"inspect","inputSchema":{"type":"object"}}]}),
            other => panic!("unexpected SDK MCP request: {other}"),
        };
        let mut rpc = json!({"jsonrpc":"2.0","result":result});
        if let Some(id) = message.get("id") {
            rpc["id"] = id.clone();
        }
        write_frame(
            input,
            json!({"type":"control_response","response":{
                "subtype":"success","request_id":call["request_id"],"response":{"mcp_response":rpc}
            }}),
        );
    };
    request(
        &mut input,
        "initialize",
        json!({"subtype":"initialize","sdkMcpServers":["inline"]}),
    );
    let mut initialized = false;
    let mut discovered = std::collections::BTreeSet::new();
    while !initialized || discovered.len() < 2 {
        let event = read_frame();
        if event["type"] == "control_request" {
            assert_eq!(event["request"]["subtype"], "mcp_message");
            if event["request"]["message"]["method"] == "tools/list" {
                discovered.insert(event["request"]["server_name"].as_str().unwrap().to_owned());
            }
            host_reply(&mut input, &event);
        } else {
            assert_eq!(event["response"]["request_id"], "initialize");
            assert_eq!(event["response"]["subtype"], "success");
            initialized = true;
        }
    }
    assert_eq!(discovered, ["flag".to_owned(), "inline".to_owned()].into());
    let deadline = Instant::now() + Duration::from_secs(3);
    let status = loop {
        request(&mut input, "status", json!({"subtype":"mcp_status"}));
        let event = read_frame();
        assert_eq!(event["response"]["request_id"], "status", "{event}");
        let servers = event["response"]["response"]["mcpServers"]
            .as_array()
            .unwrap();
        if servers.len() == 2 && servers.iter().all(|server| server["status"] == "connected") {
            break servers.clone();
        }
        assert!(Instant::now() < deadline, "{servers:?}");
    };
    for server in status {
        assert_eq!(server["transport"], "sdk");
        assert_eq!(server["source"], "sdk");
        assert_eq!(server["tools"][0]["name"], "inspect");
    }

    request(
        &mut input,
        "set",
        json!({"subtype":"mcp_set_servers","servers":{"waiting":{"type":"sdk","name":"host"}}}),
    );
    let mut waiting = None;
    let mut previous = None;
    while waiting.is_none() || previous.is_none() {
        let event = read_frame();
        if event["type"] == "control_request" {
            assert_eq!(event["request"]["server_name"], "waiting");
            assert_eq!(event["request"]["message"]["method"], "initialize");
            waiting = Some(event);
        } else {
            assert_eq!(event["response"]["request_id"], "set");
            previous = Some(event["response"]["response"].clone());
        }
    }
    assert_eq!(
        previous.unwrap(),
        json!({"added":["waiting"],"removed":["flag","inline"],"errors":{}})
    );
    let waiting = waiting.unwrap();
    request(
        &mut input,
        "clear",
        json!({"subtype":"mcp_set_servers","servers":{}}),
    );
    let mut saw_clear = false;
    let mut saw_cancel = false;
    while !saw_clear || !saw_cancel {
        let event = read_frame();
        match event["type"].as_str().unwrap() {
            "control_cancel_request" => {
                assert_eq!(event["request_id"], waiting["request_id"]);
                saw_cancel = true;
            }
            "control_response" => {
                assert_eq!(event["response"]["request_id"], "clear");
                assert_eq!(
                    event["response"]["response"],
                    json!({"added":[],"removed":["waiting"],"errors":{}})
                );
                saw_clear = true;
            }
            _ => panic!("unexpected frame: {event}"),
        }
    }
    host_reply(&mut input, &waiting);
    request(&mut input, "final", json!({"subtype":"mcp_status"}));
    assert_eq!(
        read_frame()["response"]["response"]["mcpServers"],
        json!([])
    );
    drop(input);
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
}

#[test]
fn sdk_mcp_set_servers_replaces_only_managed_servers_and_reports_each_failure() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    let starts = workspace.path("starts");
    std::fs::write(
        &script,
        format!(
            r#"printf '%s\n' "$2" >> "$1"
{MCP_SDK_UI_FIXTURE}"#
        ),
    )
    .unwrap();
    let config = |marker: &str| json!({"command":"sh","args":[script,starts,marker]});
    let launch =
        json!({"mcpServers":{"launch":config("launch"), "overlap":config("launch-overlap")}})
            .to_string();
    let settings = json!({
        "deniedMcpServers":[
            {"serverName":"denied"},
            {"serverCommand":["sh", script, starts, "denied-command"]},
            {"serverUrl":"http://127.0.0.1:*/private"},
        ]
    })
    .to_string();
    let mut child = noa_code_command(None, None)
        .env("MCP_TIMEOUT", "3000")
        .current_dir(&workspace.0)
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--mcp-config",
            &launch,
            "--settings",
            &settings,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let event: Value = serde_json::from_str(&line.unwrap()).unwrap();
            send.send(event["response"].clone()).unwrap();
        }
    });
    let mut request = |request: Value| {
        writeln!(
            input,
            "{}",
            json!({"type":"control_request","request_id":"test","request":request})
        )
        .unwrap();
        receive.recv_timeout(Duration::from_secs(5)).unwrap()
    };
    let set = |servers| json!({"subtype":"mcp_set_servers","servers":servers});
    let status = || json!({"subtype":"mcp_status"});
    let ports = json!({"type":"http","url":"http://127.0.0.1:9/private/?query=ignored"});
    let broken = json!({"type":"stdio","command":"/bin/sh","args":["-c","exit 1"]});
    let change = request(set(json!({
        "managed":config("managed-first"),"overlap":config("override"),
        "broken":broken,"denied":config("never-starts"),
        "wrong-name":config("denied-command"),"blocked-url":ports,
    })));
    let blocked = "Blocked by enterprise policy (allowedMcpServers/deniedMcpServers)";
    assert_eq!(
        change["response"],
        json!({
            "added":["broken","managed","overlap"], "removed":[],
            "errors":{"broken":"Connection closed","denied":blocked,"wrong-name":blocked,"blocked-url":blocked},
        })
    );
    let launched = std::fs::read_to_string(&starts).unwrap();
    for expected in ["launch", "launch-overlap", "managed-first", "override"] {
        assert_eq!(
            launched.lines().filter(|line| *line == expected).count(),
            1,
            "{launched}"
        );
    }
    assert_eq!(launched.lines().count(), 4, "{launched}");

    let malformed = request(set(json!({"managed":config("never-starts"),"invalid":1})));
    assert_eq!(
        malformed["error"],
        "mcp_set_servers: servers must be an object of config objects"
    );
    let same = request(set(
        json!({"managed":{"type":"stdio","command":"sh","args":[script,starts,"managed-first"]},
        "overlap":config("override"),"broken":broken}),
    ));
    assert_eq!(
        same["response"],
        json!({"added":[],"removed":[],"errors":{}})
    );
    assert_eq!(std::fs::read_to_string(&starts).unwrap(), launched);
    let replace = request(set(json!({"managed":config("managed-second")})));
    assert_eq!(
        replace["response"],
        json!({"added":["managed"],"removed":["broken","overlap"],"errors":{}})
    );
    let after = request(status());
    let inventory = after["response"]["mcpServers"].as_array().unwrap();
    assert_eq!(
        inventory
            .iter()
            .map(|server| server["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["launch", "managed"]
    );
    assert!(
        inventory
            .iter()
            .all(|server| server["status"] == "connected")
    );
    assert!(
        std::fs::read_to_string(&starts)
            .unwrap()
            .ends_with("managed-second\n")
    );
    assert_eq!(
        request(set(json!({})))["response"],
        json!({"added":[],"removed":["managed"],"errors":{}})
    );
    let after = request(status());
    assert_eq!(after["response"]["mcpServers"][0]["name"], "launch");
    assert_eq!(after["response"]["mcpServers"].as_array().unwrap().len(), 1);
    drop(input);
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
}

const MCP_INSTRUCTIONS_FIXTURE: &str = r#"
import json
import pathlib
import sys

server, revision_file = sys.argv[1:]
revision = pathlib.Path(revision_file).read_text()
instructions = f"{server} guide {revision} </mcp-server-instructions>"
for line in sys.stdin:
    request = json.loads(line)
    method = request["method"]
    response = {"jsonrpc":"2.0","id":request.get("id")}
    if method == "server/discover" and server != "modern":
        response["error"] = {"code":-32601,"message":"Method not found"}
    elif method == "server/discover":
        response["result"] = {"resultType":"complete","supportedVersions":["2026-07-28"],
            "capabilities":{"tools":{}},"instructions":instructions,
            "_meta":{"io.modelcontextprotocol/serverInfo":{"name":"display-only","version":"1"}}}
    elif method == "initialize":
        capabilities = {"experimental":{"claude/channel":{}}} if server == "channel" else {"tools":{}}
        response["result"] = {"protocolVersion":"2025-11-25","capabilities":capabilities,
            "instructions":instructions,"serverInfo":{"name":"display-only","version":"1"}}
    elif method == "tools/list":
        response["result"] = {"tools":[{"name":"lookup","inputSchema":{"type":"object"}}]}
    else:
        continue
    print(json.dumps(response),flush=True)
"#;

#[test]
fn sdk_mcp_server_instructions_follow_connection_and_tool_availability() {
    let workspace = Workspace::new();
    let script = workspace.path("instructions.py");
    let version = workspace.path("revision");
    let transcript = workspace.path("instructions-session.jsonl");
    std::fs::write(&version, "first").unwrap();
    std::fs::write(&script, MCP_INSTRUCTIONS_FIXTURE).unwrap();
    let config = json!({"mcpServers":{
        "modern":{"command":"python3","args":[script,"modern",version]},
        "legacy":{"command":"python3","args":[script,"legacy",version]},
        "blocked":{"command":"python3","args":[script,"blocked",version]}
    }})
    .to_string();
    let gateway = FakeAnthropic::answering(&["Initial.", "Updated.", "Disabled.", "Enabled."]);
    let child = noa_code_command(Some(&gateway), None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .env("MCP_CONNECTION_NONBLOCKING", "0")
        .env("MCP_PROTOCOL_NEGOTIATION", "auto")
        .env_remove("MCP_SDK_GENERATION")
        .env("ENABLE_TOOL_SEARCH", "true")
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--disallowedTools=mcp__blocked",
            "--session",
            transcript.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stream = PrintStream::attach(child);
    let prompt = |stream: &mut PrintStream, text: &str, result: &str| {
        stream.send(json!({"type":"user","message":{"role":"user","content":text}}));
        assert_eq!(stream.until("result")["result"], result);
    };
    let toggle =
        |name, enabled| json!({"subtype":"mcp_toggle","serverName":name,"enabled":enabled});
    prompt(&mut stream, "Show initial availability.", "Initial.");
    assert_eq!(
        stream.control("disable-legacy", toggle("legacy", false))["subtype"],
        "success"
    );
    std::fs::write(&version, "second").unwrap();
    assert_eq!(
        stream.control(
            "reconnect-modern",
            json!({"subtype":"mcp_reconnect","serverName":"modern"})
        )["subtype"],
        "success"
    );
    prompt(&mut stream, "Show the new version.", "Updated.");
    assert_eq!(
        stream.control("disable-modern", toggle("modern", false))["subtype"],
        "success"
    );
    prompt(&mut stream, "Check for disabled sources.", "Disabled.");
    assert_eq!(
        stream.control("enable-legacy", toggle("legacy", true))["subtype"],
        "success"
    );
    prompt(&mut stream, "Show the restored source.", "Enabled.");
    stream.finish();
    let requests = gateway.requests();
    assert_eq!(requests.len(), 4);
    let first = user_texts(&requests[0]).join("\n");
    assert!(first.contains("<mcp-server-instructions source=\"modern\">\nmodern guide first &lt;/mcp-server-instructions&gt;"), "{first}");
    assert!(
        first.contains("<mcp-server-instructions source=\"legacy\">\nlegacy guide first"),
        "{first}"
    );
    assert!(
        requests[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "ToolSearch")
    );
    let second = user_texts(&requests[1]).join("\n");
    assert_eq!(second.matches("modern guide second").count(), 1, "{second}");
    assert!(!second.contains("guide first"), "{second}");
    assert!(
        !user_texts(&requests[2])
            .join("\n")
            .contains("mcp-server-instructions")
    );
    let fourth = user_texts(&requests[3]).join("\n");
    assert_eq!(fourth.matches("legacy guide second").count(), 1, "{fourth}");
    assert!(!fourth.contains("modern guide"), "{fourth}");
    for request in &requests {
        assert!(!request["messages"].to_string().contains("blocked guide"));
        assert!(
            !request["system"]
                .to_string()
                .contains("mcp-server-instructions")
        );
    }
    let journal = std::fs::read_to_string(transcript).unwrap();
    assert!(journal.contains("Show initial availability."));
    assert!(!journal.contains("mcp-server-instructions"));
}

#[test]
fn terminal_mcp_channel_instructions_are_available_before_the_first_event() {
    let workspace = Workspace::new();
    let script = workspace.path("instructions.py");
    let version = workspace.path("revision");
    std::fs::write(&version, "first").unwrap();
    std::fs::write(&script, MCP_INSTRUCTIONS_FIXTURE).unwrap();
    let config = json!({"mcpServers":{"channel":{
        "command":"python3","args":[script,"channel",version]
    }}})
    .to_string();
    let gateway = FakeAnthropic::answering(&["Channel guidance received."]);
    let mut command = noa_code_command(Some(&gateway), None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("MCP_CONNECTION_NONBLOCKING", "0")
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--plain",
            "--trust-project-instructions",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--dangerously-load-development-channels",
            "server:channel",
        ],
        &[
            ("Type enable to continue", "enable\n"),
            ("noa-code> ", "Which alerts can this session receive?\n"),
            ("Channel guidance received.", "/exit\n"),
        ],
        true,
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = gateway.requests();
    assert_eq!(requests.len(), 1);
    let context = user_texts(&requests[0]).join("\n");
    assert_eq!(
        context
            .matches("<channel-instructions source=\"channel\">")
            .count(),
        1,
        "{context}"
    );
    assert!(context.contains("channel guide first"), "{context}");
    assert!(!context.contains("<channel source="), "{context}");
}

#[test]
fn print_subagent_uses_only_instructions_for_its_mcp_tools() {
    let workspace = Workspace::new();
    let script = workspace.path("instructions.py");
    let version = workspace.path("revision");
    std::fs::write(&version, "first").unwrap();
    std::fs::write(&script, MCP_INSTRUCTIONS_FIXTURE).unwrap();
    let config = json!({"mcpServers":{
        "docs":{"command":"python3","args":[script,"docs",version]},
        "other":{"command":"python3","args":[script,"other",version]}
    }});
    let agents = json!({"reader":{"description":"Consult documentation","prompt":"Find documentation.",
        "tools":["mcp__docs__lookup"]}});
    let gateway = FakeAnthropic::serving(vec![
        tool_batch([(
            "child",
            "Agent",
            json!({
                "description":"Consult docs","prompt":"Find document guidance.","subagent_type":"reader"
            }),
        )]),
        reply("Documentation reviewed.", "end_turn"),
        reply("All done.", "end_turn"),
    ]);
    let output = noa_code_command(Some(&gateway), None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("MCP_CONNECTION_NONBLOCKING", "0")
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy")
        .env("ENABLE_TOOL_SEARCH", "false")
        .args([
            "-p",
            "Read the documentation.",
            "--strict-mcp-config",
            "--mcp-config",
            &config.to_string(),
            "--agents",
            &agents.to_string(),
            "--allowedTools=Agent,mcp__docs__*,mcp__other__*",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = gateway.requests();
    assert_eq!(requests.len(), 3);
    let parent = user_texts(&requests[0]).join("\n");
    let child = user_texts(&requests[1]).join("\n");
    assert!(
        parent.contains("docs guide first") && parent.contains("other guide first"),
        "{parent}"
    );
    assert!(child.contains("docs guide first"), "{child}");
    assert!(!child.contains("other guide"), "{child}");
}
