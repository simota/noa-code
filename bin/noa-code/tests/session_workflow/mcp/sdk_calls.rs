use super::support::MCP_SDK_UI_FIXTURE;
use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::mcp_fixtures::MCP_RESOURCE_FIXTURE;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::Path;

#[test]
fn print_mcp_exposes_resource_tools_and_honors_server_denials() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_RESOURCE_FIXTURE).unwrap();
    let config = json!({"mcpServers":{"example":{"command":"sh","args":[script]}}}).to_string();
    let run = |options: &[&str]| {
        let mut args = vec![
            "-p",
            "/mcp",
            "--output-format",
            "stream-json",
            "--verbose",
            "--mcp-config",
            &config,
            "--strict-mcp-config",
        ];
        args.extend(options);
        let output = noa_code(None, &args, "");
        assert!(output.status.success(), "{}", text(&output).1);
        let event: Value = serde_json::from_str(text(&output).0.lines().next().unwrap()).unwrap();
        assert_eq!(
            event["mcp_servers"],
            json!([{"name":"example","status":"connected"}])
        );
        event["tools"].clone()
    };
    assert_eq!(
        run(&[]),
        json!(["ListMcpResourcesTool", "ReadMcpResourceTool"])
    );
    assert_eq!(run(&["--disallowedTools=mcp__example__*"]), json!([]));
    assert_eq!(run(&["--disallowedTools=mcp__example"]), json!([]));
    assert_eq!(
        run(&["--settings", r#"{"permissions":{"deny":["mcp__example"]}}"#]),
        json!([])
    );
    assert_eq!(
        run(&["--tools=ReadMcpResourceTool"]),
        json!(["ReadMcpResourceTool"])
    );
}

#[test]
fn project_mcp_toggle_applies_to_strict_config_from_a_subdirectory_after_restart() {
    let workspace = Workspace::new();
    workspace.init_git();
    let other = Workspace::new();
    other.init_git();
    let config_home = Workspace::new();
    let subdir = workspace.path("sub");
    std::fs::create_dir(&subdir).unwrap();
    let marker = workspace.path("started");
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        format!(
            r#"touch "$1"
{MCP_SDK_UI_FIXTURE}"#
        ),
    )
    .unwrap();
    let config =
        json!({"mcpServers":{"example":{"command":"sh","args":[script, marker]}}}).to_string();
    let settings = config_home.path(".claude.json");
    let project = workspace.0.canonicalize().unwrap();
    std::fs::write(
        &settings,
        json!({
            "projects": { (project.to_str().unwrap()): {"disabledMcpServers": ["example"]} },
            "mcpServers": {"excluded": {"command": "sh", "args": [script, marker]}}
        })
        .to_string(),
    )
    .unwrap();
    let run = |cwd: &Path| {
        let output = noa_code_command(None, None)
            .env("CLAUDE_CONFIG_DIR", &config_home.0)
            .current_dir(cwd)
            .args([
                "-p",
                "/mcp",
                "--strict-mcp-config",
                "--setting-sources",
                "",
                "--mcp-config",
                &config,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        text(&output).0
    };
    let disabled = run(&subdir);
    assert!(
        disabled.contains("example  disabled · Disabled in this project"),
        "{disabled}"
    );
    assert!(!disabled.contains("excluded"));
    assert!(!marker.exists());
    let connected = run(&other.0);
    assert!(connected.contains("example  connected"), "{connected}");
    assert!(!connected.contains("excluded"));
    assert!(marker.exists());
}

#[test]
fn sdk_mcp_read_only_calls_accept_out_of_order_host_responses() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            ("alpha", "mcp__host__lookup", json!({"key":"alpha"})),
            ("beta", "mcp__host__lookup", json!({"key":"beta"})),
        ]),
        reply("Lookups completed.", "end_turn"),
    ]);
    let config = json!({"mcpServers":{"host":{"type":"sdk","name":"host","alwaysLoad":true}}});
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--strict-mcp-config",
            "--mcp-config",
            &config.to_string(),
            "--allowedTools=mcp__host__lookup",
        ],
    );
    let reply_to_host = |stream: &mut PrintStream, call: &Value, result: Value| {
        assert_eq!(call["request"]["subtype"], "mcp_message", "{call}");
        assert_eq!(call["request"]["server_name"], "host");
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":call["request_id"],"response":{"mcp_response":{
                "jsonrpc":"2.0","id":call["request"]["message"]["id"],"result":result
            }}
        }}));
    };
    stream.send(
        json!({"type":"control_request","request_id":"init","request":{"subtype":"initialize"}}),
    );
    let mut initialized = false;
    let mut listed = false;
    while !initialized || !listed {
        let event = stream.event();
        match event["type"].as_str() {
            Some("control_request") => {
                let message = &event["request"]["message"];
                let result = match message["method"].as_str().unwrap() {
                    "initialize" => json!({
                        "protocolVersion":message["params"]["protocolVersion"],
                        "capabilities":{"tools":{}},
                        "serverInfo":{"name":"parallel SDK fixture","version":"1"}
                    }),
                    "notifications/initialized" => json!({}),
                    "tools/list" => {
                        listed = true;
                        json!({"tools":[{"name":"lookup","annotations":{"readOnlyHint":true},"inputSchema":{"type":"object"}}]})
                    }
                    method => panic!("unexpected SDK MCP request: {method}"),
                };
                reply_to_host(&mut stream, &event, result);
            }
            Some("control_response") => {
                assert_eq!(event["response"]["request_id"], "init");
                assert_eq!(event["response"]["subtype"], "success");
                initialized = true;
            }
            _ => (),
        }
    }
    stream.send(json!({"type":"user","message":{"role":"user","content":"Run both lookups."}}));
    let first = stream.until("control_request");
    let second = stream.until("control_request");
    assert_ne!(first["request_id"], second["request_id"]);
    assert_ne!(
        first["request"]["message"]["id"],
        second["request"]["message"]["id"]
    );
    for call in [second, first] {
        let message = &call["request"]["message"];
        assert_eq!(message["method"], "tools/call");
        reply_to_host(
            &mut stream,
            &call,
            json!({"content":[
                {"type":"text","text":message["params"]["arguments"]["key"]}
            ]}),
        );
    }
    assert_eq!(stream.until("result")["result"], "Lookups completed.");
    stream.finish();
    let requests = server.requests();
    let results = requests[1]["messages"][2]["content"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["tool_use_id"], "alpha");
    assert_eq!(results[0]["content"], "alpha");
    assert_eq!(results[1]["tool_use_id"], "beta");
    assert_eq!(results[1]["content"], "beta");
}
