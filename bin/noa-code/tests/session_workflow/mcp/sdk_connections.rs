use super::support::MCP_SDK_UI_FIXTURE;
use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn sdk_mcp_reconnect_and_toggle_refresh_inventory_and_cancel_an_inflight_call() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    let version = workspace.path("version");
    let marker = workspace.path("in-flight");
    std::fs::write(&version, "first\n").unwrap();
    std::fs::write(
        &script,
        r#"
IFS= read -r version < "$1"
[ "$version" = fail ] && exit 1
while IFS= read -r request; do
    case "$request" in
        *'"method":"initialize"'*) result='{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"Fixture","version":"'"$version"'"}}' ;;
        *'"method":"tools/list"'*)
            if [ "$version" = pending ]; then
                : > "$2"
                while :; do sleep 1; done
            fi
            result='{"tools":[{"name":"'"$version"'","inputSchema":{"type":"object"}}]}' ;;
        *'"method":"tools/call"'*'"wait":true'*)
            : > "$2"
            while :; do sleep 1; done ;;
        *'"method":"tools/call"'*) result='{"content":[{"type":"text","text":"'"$version"'"}]}' ;;
        *) continue ;;
    esac
    id=${request#*\"id\":}
    id=${id%%,*}
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#,
    )
    .unwrap();
    let config =
        json!({"mcpServers":{"fixture":{"command":"sh","args":[script, version, marker]}}})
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
            "--allowedTools=mcp__fixture__*",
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
            let event: Value = serde_json::from_str(&line.unwrap()).unwrap();
            send.send(event["response"].clone()).unwrap();
        }
    });
    let command = |input: &mut std::process::ChildStdin, id: &str, request: Value| {
        writeln!(
            input,
            "{}",
            json!({"type":"control_request","request_id":id,"request":request})
        )
        .unwrap();
    };
    let next = || receive.recv_timeout(Duration::from_secs(5)).unwrap();
    let request = |input: &mut std::process::ChildStdin, id: &str, request: Value| {
        command(input, id, request);
        let reply = next();
        assert_eq!(reply["request_id"], id);
        reply
    };
    let status = || json!({"subtype":"mcp_status"});
    let reconnect = || json!({"subtype":"mcp_reconnect","serverName":"fixture"});
    let toggle = |enabled| json!({"subtype":"mcp_toggle","serverName":"fixture","enabled":enabled});
    let call = |tool, wait| json!({"subtype":"mcp_call","tool":tool,"arguments":{"wait":wait}});

    let initial = request(&mut input, "initial", status());
    assert_eq!(
        initial["response"]["mcpServers"][0]["serverInfo"]["version"],
        "first"
    );
    std::fs::write(&version, "second\n").unwrap();
    assert_eq!(
        request(&mut input, "reconnect", reconnect()),
        json!({"subtype":"success","request_id":"reconnect"})
    );
    let updated = request(&mut input, "updated", status());
    let server = &updated["response"]["mcpServers"][0];
    assert_eq!(server["serverInfo"]["version"], "second");
    assert_eq!(server["tools"][0]["name"], "mcp__fixture__second");
    assert_eq!(
        request(&mut input, "old", call("mcp__fixture__first", false))["subtype"],
        "error"
    );
    let result = request(&mut input, "new", call("mcp__fixture__second", false));
    assert_eq!(
        result["response"]["content"][0]["text"], "second",
        "{result}"
    );

    command(&mut input, "in-flight", call("mcp__fixture__second", true));
    let wait_for_server = || {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !marker.exists() {
            assert!(
                Instant::now() < deadline,
                "the MCP request must be in flight"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait_for_server();
    command(&mut input, "disable", toggle(false));
    let responses = [next(), next()]
        .into_iter()
        .map(|response| {
            (
                response["request_id"].as_str().unwrap().to_owned(),
                response,
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(
        responses["disable"],
        json!({"subtype":"success","request_id":"disable"})
    );
    assert_eq!(responses["in-flight"]["subtype"], "error");
    assert!(
        responses["in-flight"]["error"]
            .as_str()
            .unwrap()
            .contains("disconnected")
    );

    let disabled = request(&mut input, "disabled", status());
    assert_eq!(disabled["response"]["mcpServers"][0]["status"], "disabled");
    assert!(disabled["response"]["mcpServers"][0].get("tools").is_none());
    assert_eq!(
        request(&mut input, "blocked", reconnect())["error"],
        "MCP server fixture is disabled — enable it (mcp_toggle) before reconnecting"
    );
    std::fs::write(&version, "fail\n").unwrap();
    let failure = request(&mut input, "enable-failure", toggle(true));
    assert_eq!(failure["error"], "Connection closed");
    assert_eq!(
        request(&mut input, "failed", status())["response"]["mcpServers"][0]["status"],
        "failed"
    );
    std::fs::write(&version, "second\n").unwrap();
    assert_eq!(
        request(&mut input, "recover", reconnect())["subtype"],
        "success"
    );

    std::fs::remove_file(&marker).unwrap();
    std::fs::write(&version, "pending\n").unwrap();
    command(&mut input, "waiting", reconnect());
    wait_for_server();
    assert_eq!(
        request(&mut input, "pending", status())["response"]["mcpServers"][0]["status"],
        "pending"
    );
    command(&mut input, "supersede", toggle(false));
    let replies = [next(), next()];
    assert!(
        replies
            .iter()
            .any(|reply| reply["request_id"] == "supersede" && reply["subtype"] == "success")
    );
    assert!(replies.iter().any(|reply| reply["request_id"] == "waiting"
        && reply["error"] == "MCP connection change superseded: fixture"));
    assert_eq!(
        request(&mut input, "stays-disabled", status())["response"]["mcpServers"][0]["status"],
        "disabled"
    );
    drop(input);
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
}

#[test]
fn sdk_mcp_enable_preserves_project_server_approval() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let script = workspace.path("server.sh");
    let marker = workspace.path("started");
    std::fs::write(&script, format!("touch started\n{MCP_STDIO_FIXTURE}")).unwrap();
    std::fs::write(
        workspace.path(".mcp.json"),
        json!({"mcpServers":{"fixture":{"command":"sh","args":[script]}}}).to_string(),
    )
    .unwrap();
    let mut child = noa_code_command(None, None)
        .env("CLAUDE_CONFIG_DIR", &config.0)
        .env("XDG_STATE_HOME", &config.0)
        .current_dir(&workspace.0)
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut input = child.stdin.take().unwrap();
        for (id, request) in [
            (
                "enable",
                json!({"subtype":"mcp_toggle","serverName":"fixture","enabled":true}),
            ),
            ("status", json!({"subtype":"mcp_status"})),
        ] {
            writeln!(
                input,
                "{}",
                json!({"type":"control_request","request_id":id,"request":request})
            )
            .unwrap();
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let (stdout, _) = text(&output);
    let responses = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["response"].clone())
        .collect::<Vec<_>>();
    assert_eq!(responses[0]["error"], "Project approval required");
    assert_eq!(
        responses[1]["response"]["mcpServers"][0]["status"],
        "disabled"
    );
    assert!(!marker.exists());
}

#[test]
fn sdk_mcp_empty_remote_urls_stay_pending_until_an_explicit_connection_request() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_STDIO_FIXTURE).unwrap();
    let placeholder = json!({
        "type":"http", "url":"", "headersHelper":"touch unexpected-helper; printf '{}'"
    });
    let config = json!({"mcpServers":{"fixture":placeholder}}).to_string();
    let mut stream = PrintStream::offline(
        &workspace,
        &["--strict-mcp-config", "--mcp-config", &config],
    );
    let mcp_status = json!({"subtype":"mcp_status"});
    let initial = stream.control("initial", mcp_status.clone());
    assert_eq!(
        initial["response"]["mcpServers"],
        json!([
            {"name":"fixture", "scope":"dynamic", "source":"dynamic", "status":"pending"}
        ])
    );
    let error = "No URL configured for this server";
    for (subtype, request) in [
        (
            "mcp_toggle",
            json!({"subtype":"mcp_toggle","serverName":"fixture","enabled":true}),
        ),
        (
            "mcp_reconnect",
            json!({"subtype":"mcp_reconnect","serverName":"fixture"}),
        ),
    ] {
        assert_eq!(stream.control(subtype, request)["error"], error);
    }
    let added = stream.control(
        "add",
        json!({"subtype":"mcp_set_servers","servers":{"later":placeholder}}),
    );
    assert_eq!(
        added["response"],
        json!({"added":["later"],"removed":[],"errors":{"later":error}})
    );
    let after = stream.control("after", mcp_status.clone());
    let servers = after["response"]["mcpServers"].as_array().unwrap();
    assert_eq!(servers.len(), 2);
    for server in servers {
        assert_eq!(server["status"], "failed");
        assert_eq!(server["error"], error);
    }
    let replaced = stream.control(
        "replace",
        json!({"subtype":"mcp_set_servers","servers":{"later":{
            "command":"sh","args":[script]
        }}}),
    );
    assert_eq!(
        replaced["response"],
        json!({"added":["later"],"removed":[],"errors":{}})
    );
    let status = stream.control("updated", mcp_status);
    assert_eq!(status["response"]["mcpServers"][1]["status"], "connected");
    assert_eq!(
        status["response"]["mcpServers"][1]["tools"][0]["name"],
        "mcp__later__lookup"
    );
    stream.finish();
    assert!(!workspace.path("unexpected-helper").exists());
}

#[test]
fn sdk_mcp_status_and_resource_read_work_without_opening_a_model() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_SDK_UI_FIXTURE).unwrap();
    let config = json!({"mcpServers":{"example":{"command":"sh","args":[script]}}}).to_string();
    let read = |server: &str, uri: &str| json!({"subtype":"mcp_read_resource","serverName":server,"uri":uri});
    let requests = [
        ("init", json!({"subtype":"initialize"})),
        ("status", json!({"subtype":"mcp_status"})),
        ("scheme", read("example", "doc://project")),
        ("missing", read("missing", "ui://widgets/project")),
        ("widget", read("example", "ui://widgets/project")),
    ]
    .into_iter()
    .map(|(id, request)| {
        json!({"type":"control_request","request_id":id,"request":request}).to_string() + "\n"
    })
    .collect::<String>();
    let run = |args: &[&str]| {
        let mut flags = vec![
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--mcp-config",
            &config,
            "--strict-mcp-config",
        ];
        flags.extend_from_slice(args);
        let output = noa_code(None, &flags, &requests);
        assert!(output.status.success(), "{}", text(&output).1);
        text(&output)
            .0
            .lines()
            .map(|line| {
                let event: Value = serde_json::from_str(line).unwrap();
                assert_eq!(event["type"], "control_response");
                (
                    event["response"]["request_id"].as_str().unwrap().to_owned(),
                    event["response"].clone(),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let responses = run(&[]);
    assert_eq!(responses.len(), 5);
    assert!(
        responses["init"]["response"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("mcp_read_resource_v1"))
    );
    let server = &responses["status"]["response"]["mcpServers"][0];
    assert_eq!(server["name"], "example");
    assert_eq!(server["source"], "dynamic");
    assert_eq!(
        server["serverInfo"],
        json!({"name":"Widgets","version":"1"})
    );
    assert_eq!(server["tools"][0]["annotations"], json!({"readOnly":true}));
    assert_eq!(
        server["tools"][0]["_meta"],
        json!({"ui":{"resourceUri":"ui://widgets/project","visibility":["model","app"]}})
    );
    assert_eq!(
        server["tools"][1]["_meta"]["ui"]["visibility"],
        json!(["app"])
    );
    let model_tools = noa_code(
        None,
        &[
            "-p",
            "/mcp",
            "--output-format",
            "stream-json",
            "--verbose",
            "--mcp-config",
            &config,
            "--strict-mcp-config",
        ],
        "",
    );
    assert!(model_tools.status.success(), "{}", text(&model_tools).1);
    let model_init: Value =
        serde_json::from_str(text(&model_tools).0.lines().next().unwrap()).unwrap();
    assert_eq!(
        model_init["tools"],
        json!([
            "ListMcpResourcesTool",
            "ReadMcpResourceTool",
            "mcp__example__widget"
        ])
    );
    assert_eq!(
        responses["scheme"]["error"],
        "mcp_read_resource: uri must use the ui:// scheme"
    );
    assert_eq!(responses["missing"]["error"], "Server not found: missing");
    assert_eq!(
        responses["widget"]["response"]["contents"],
        json!([
            {"uri":"ui://widgets/project","mimeType":"text/html;profile=mcp-app","text":"<h1>Widget</h1>","_meta":{"ui":{"csp":{"resourceDomains":["https://example.test"]}}}},
            {"uri":"ui://widgets/asset","blob":"eA=="},
        ])
    );
    let denied = run(&["--settings", r#"{"permissions":{"deny":["mcp__example"]}}"#]);
    assert_eq!(denied["widget"]["subtype"], "error");
    assert_eq!(
        denied["status"]["response"]["mcpServers"][0]["tools"],
        json!([])
    );
    let denied = run(&["--disallowedTools=ReadMcpResourceTool"]);
    assert_eq!(denied["widget"]["subtype"], "error");
}

#[test]
fn sdk_mcp_call_runs_an_app_tool_only_with_permission_and_returns_typed_output() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_SDK_UI_FIXTURE).unwrap();
    let config = json!({"mcpServers":{"example":{"command":"sh","args":[script]}}}).to_string();
    let run = |tool: &str, arguments: Value, rules: &[&str]| {
        let frame = json!({"type":"control_request","request_id":"call","request":{"subtype":"mcp_call","tool":tool,"arguments":arguments}});
        let mut args = vec![
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--mcp-config",
            &config,
            "--strict-mcp-config",
        ];
        args.extend_from_slice(rules);
        let output = noa_code(None, &args, &(frame.to_string() + "\n"));
        assert!(output.status.success(), "{}", text(&output).1);
        let frame: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(frame["type"], "control_response");
        assert_eq!(frame["response"]["request_id"], "call");
        frame["response"].clone()
    };
    let name = "mcp__example__widget_ui";
    let allow = ["--allowedTools=mcp__example__widget_ui"];
    let response = run(name, json!({"label":"test"}), &allow);
    assert_eq!(response["subtype"], "success");
    assert_eq!(
        response["response"],
        json!({"content":[{"type":"text","text":"called with test"}],"structuredContent":{"label":"test"},"_meta":{"ui":{"ready":true}}})
    );
    let failure = run(name, json!({"fail":true}), &allow);
    assert_eq!(
        failure["response"],
        json!({"isError":true,"content":[{"type":"text","text":"cannot render"}]})
    );
    let denied = run(name, json!({"label":"test"}), &[]);
    assert_eq!(
        denied["error"],
        "permission required by Claude Code settings"
    );
    let denied = run(
        name,
        json!({"label":"test"}),
        &[allow[0], "--disallowedTools=mcp__example"],
    );
    assert_eq!(denied["subtype"], "error");
    let invalid = run("Read", json!({}), &[]);
    assert_eq!(
        invalid["error"],
        "Not a fully-qualified MCP tool name: Read"
    );
}
