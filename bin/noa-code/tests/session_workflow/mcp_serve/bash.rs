use crate::support::mcp_fixtures::mcp_stdio_initialized_command;
use crate::support::mcp_fixtures::mcp_stdio_request;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[test]
fn mcp_serve_runs_and_stops_background_bash() {
    let workspace = Workspace::new();
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-11-25", &[], None);
    let list = mcp_stdio_request(&mut stream, json!(1), "tools/list", json!({}));
    let bash = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "Bash")
        .unwrap();
    assert_eq!(
        bash["inputSchema"]["properties"]["run_in_background"]["type"],
        "boolean"
    );
    let mut next = 2;
    let mut call = |name: &str, arguments: Value| {
        let response = mcp_stdio_request(
            &mut stream,
            json!(next),
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        );
        next += 1;
        response
    };
    let text = |response: &Value| {
        let content = response["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str::<Value>(content).unwrap_or_else(|error| panic!("{content}: {error}"))
    };
    let bash = text(&call(
        "Bash",
        json!({"command":"printf hello","description":"Read fixture output"}),
    ));
    assert_eq!(bash["stdout"], "hello", "{bash}");
    let background = text(&call(
        "Bash",
        json!({
            "command":"printf 'background started'; sleep 30",
            "run_in_background":true
        }),
    ));
    let id = background["backgroundTaskId"].as_str().unwrap();
    let output = PathBuf::from(background["backgroundOutputPath"].as_str().unwrap());
    let deadline = Instant::now() + Duration::from_secs(5);
    while std::fs::read_to_string(&output).unwrap() != "background started" {
        assert!(Instant::now() < deadline, "{background}");
        std::thread::sleep(Duration::from_millis(10));
    }
    let read = text(&call("Read", json!({"file_path":output})));
    assert_eq!(read["file"]["content"], "background started", "{read}");
    let stop = call("TaskStop", json!({"task_id":id}));
    assert!(stop["result"]["isError"].is_null(), "{stop}");
    stream.finish();
    std::fs::remove_file(output).unwrap();
}

#[test]
fn mcp_serve_reads_cancellation_and_ping_while_a_tool_is_running() {
    let workspace = Workspace::new();
    let mut stream = mcp_stdio_initialized_command(&workspace, "2024-11-05", &[], None);
    writeln!(stream.child.stdin.as_mut().unwrap(), "{{").unwrap();
    assert_eq!(stream.event()["error"]["code"], -32700);
    stream.send(
        json!({"jsonrpc":"2.0","id":"long","method":"tools/call","params":{
            "name":"Bash","arguments":{"command":"touch started; sleep 30; touch completed"}
        }}),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !workspace.path("started").exists() {
        assert!(Instant::now() < deadline, "Bash did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    stream.send(
        json!({"jsonrpc":"2.0","id":"queued","method":"tools/call","params":{
            "name":"Bash","arguments":{"command":"touch queued"}
        }}),
    );
    let ping = mcp_stdio_request(&mut stream, json!(1), "ping", json!({}));
    assert_eq!(ping["result"], json!({}));
    for id in ["queued", "long"] {
        stream.send(
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id}}),
        );
    }
    let next = mcp_stdio_request(
        &mut stream,
        json!(2),
        "tools/call",
        json!({"name":"Bash","arguments":{"command":"printf still-running"}}),
    );
    assert!(
        next["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("still-running")
    );
    stream.finish();
    assert!(!workspace.path("queued").exists());
    assert!(!workspace.path("completed").exists());
}

#[test]
fn mcp_serve_honors_restricted_launch_mode() {
    let workspace = Workspace::new();
    let outside = Workspace::new();
    let file = outside.path("fixture.txt");
    std::fs::write(&file, "restricted test data").unwrap();
    let mut stream =
        mcp_stdio_initialized_command(&workspace, "2025-11-25", &["--restricted"], None);
    let result = mcp_stdio_request(&mut stream, json!(1), "tools/list", json!({}));
    let tools = result["result"]["tools"].as_array().unwrap();
    assert!(!tools.iter().any(|tool| tool["name"] == "Bash"), "{result}");
    assert!(
        !tools
            .iter()
            .any(|tool| tool["name"] == "EnterWorktree" || tool["name"] == "ExitWorktree"),
        "{result}"
    );
    assert!(
        !tools
            .iter()
            .any(|tool| tool["name"] == "WebFetch" || tool["name"] == "WebSearch"),
        "{result}"
    );
    let denied = mcp_stdio_request(
        &mut stream,
        json!(2),
        "tools/call",
        json!({"name":"Read","arguments":{"file_path":file}}),
    );
    assert_eq!(denied["result"]["isError"], true, "{denied}");
    assert!(
        !denied.to_string().contains("restricted test data"),
        "{denied}"
    );
    stream.finish();
}
