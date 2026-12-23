use super::support::MCP_SERVER_TASK_FIXTURE;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::renderer_fixtures::save_focus_fixture;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn sdk_mcp_server_tasks_poll_answer_roots_and_stop_remotely() {
    for outcome in [
        "completed",
        "stopped",
        "exit",
        "wrong_handle",
        "unsupported_input",
    ] {
        let workspace = Workspace::new();
        let script = workspace.path("server.sh");
        std::fs::write(&script, MCP_SERVER_TASK_FIXTURE).unwrap();
        let config =
            json!({"mcpServers":{"fixture":{"command":"sh","args":[script,outcome]}}}).to_string();
        let server = FakeAnthropic::serving(vec![
            tool_batch([("lookup", "mcp__fixture__lookup", json!({"query":"export"}))]),
            reply("Continuing while the export runs.", "end_turn"),
            reply("The export task ended.", "end_turn"),
        ]);
        let child = noa_code_command(Some(&server), None)
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("MCP_PROTOCOL_NEGOTIATION", "auto")
            .env("CLAUDE_AUTO_BACKGROUND_TASKS", "1")
            .env("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS", "120000")
            .env("XDG_STATE_HOME", &workspace.0)
            .current_dir(&workspace.0)
            .args([
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--no-session-persistence",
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
            .send(json!({"type":"user","message":{"role":"user","content":"Export the report."}}));
        let mut id = None;
        let mut notification = None;
        loop {
            let event = stream.event();
            if event["subtype"] == "task_started" {
                assert_eq!(event["task_type"], "mcp_task");
                assert_eq!(event["tool_use_id"], "lookup");
                id = event["task_id"].as_str().map(str::to_owned);
            }
            if event["subtype"] == "task_notification" {
                notification = Some(event.clone());
            }
            if event["type"] == "result" {
                assert_eq!(event["result"], "Continuing while the export runs.");
                break;
            }
        }
        let id = id.expect("remote task starts without waiting for the background threshold");
        if outcome == "stopped" {
            stream.send(json!({"type":"control_request","request_id":"stop",
                "request":{"subtype":"stop_task","task_id":id}}));
        }
        if outcome != "exit" {
            loop {
                let event = stream.event();
                if event["subtype"] == "task_notification" {
                    notification = Some(event.clone());
                }
                if event["type"] == "result" {
                    assert_eq!(event["result"], "The export task ended.");
                    break;
                }
            }
            let notification = notification.expect("remote task result event");
            assert_eq!(notification["task_id"], id);
            assert_eq!(notification["tool_use_id"], "lookup");
            assert_eq!(
                notification["status"],
                match outcome {
                    "completed" => "completed",
                    "stopped" => "stopped",
                    _ => "failed",
                }
            );
        }
        stream.finish();
        let frames = |path| {
            std::fs::read_to_string(workspace.path(path))
                .map(|input| {
                    input
                        .lines()
                        .map(|line| serde_json::from_str::<Value>(line).unwrap())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let calls = frames("initial.jsonl");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["params"]["arguments"], json!({"query":"export"}));
        assert_eq!(
            calls[0]["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"]["extensions"],
            json!({"io.modelcontextprotocol/tasks":{}}),
        );
        let polls = frames("polls.jsonl");
        if outcome != "exit" {
            assert!(!polls.is_empty());
        }
        assert!(
            polls
                .iter()
                .all(|frame| frame["params"]["taskId"] == "report-42")
        );
        let updates = frames("updates.jsonl");
        let cancels = frames("cancels.jsonl");
        match outcome {
            "completed" => {
                assert_eq!(polls.len(), 3);
                assert_eq!(updates.len(), 1);
                assert_eq!(
                    updates[0]["params"]["inputResponses"]["workspace"]["roots"][0]["uri"],
                    reqwest::Url::from_file_path(workspace.0.canonicalize().unwrap())
                        .unwrap()
                        .as_str(),
                );
                assert!(
                    server.requests()[2]["messages"]
                        .to_string()
                        .contains("Export complete")
                );
                assert!(cancels.is_empty());
            }
            "exit" => assert!(cancels.is_empty()),
            _ => {
                assert_eq!(cancels.len(), 1);
                assert_eq!(cancels[0]["params"]["taskId"], "report-42");
                assert!(updates.is_empty());
                assert!(
                    !server.requests()[2]["messages"]
                        .to_string()
                        .contains("wrong result")
                );
            }
        }
    }
}

#[test]
fn sdk_mcp_server_task_resumes_the_original_session_and_checks_connection_settings() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_SERVER_TASK_FIXTURE).unwrap();
    let session = "550e8400-e29b-41d4-a716-446655440000";
    let transcript = workspace.path(&format!("noa-code/sessions/{session}/print.jsonl"));
    let task_store = transcript.with_file_name("print.jsonl.mcp-tasks");
    let command = |server: &FakeAnthropic, transport_arg: &str| {
        let config =
            json!({"mcpServers":{"fixture":{"command":"sh","args":[script,transport_arg]}}});
        let mut command = noa_code_command(Some(server), None);
        command
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("DISABLE_COMPACT", "1")
            .env("MCP_PROTOCOL_NEGOTIATION", "auto")
            .env("CLAUDE_AUTO_BACKGROUND_TASKS", "1")
            .env("XDG_STATE_HOME", &workspace.0)
            .current_dir(&workspace.0)
            .args([
                "-p",
                "--allowedTools=mcp__fixture__lookup",
                "--strict-mcp-config",
                "--mcp-config",
                &config.to_string(),
            ]);
        command
    };
    let stream = |mut command: std::process::Command, extra: &[&str]| {
        PrintStream::attach(
            command
                .args([
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                ])
                .args(extra)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        )
    };
    let send_prompt = |stream: &mut PrintStream, prompt: &str| {
        stream.send(json!({"type":"user","message":{"role":"user","content":prompt}}));
    };
    let initial = FakeAnthropic::serving(vec![
        tool_batch([("export", "mcp__fixture__lookup", json!({}))]),
        reply("Export started.", "end_turn"),
    ]);
    let mut first = stream(command(&initial, "resume"), &["--session-id", session]);
    send_prompt(&mut first, "Export the report.");
    let mut task_id = None;
    loop {
        let frame = first.event();
        if frame["subtype"] == "task_started" {
            task_id = frame["task_id"].as_str().map(str::to_owned);
        }
        if frame["type"] == "result" {
            assert_eq!(frame["result"], "Export started.");
            break;
        }
    }
    let task_id = task_id.expect("MCP task ID");
    let task_file = task_store.join(format!("{task_id}.json"));
    assert!(task_file.is_file());
    first.finish();
    let count =
        |name| std::fs::read_to_string(workspace.path(name)).map_or(0, |text| text.lines().count());
    let first_polls = count("polls.jsonl");

    let one_shot = FakeAnthropic::answering(&["One-shot reply."]);
    let output = command(&one_shot, "resume")
        .args(["--resume", session, "Another question."])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(count("polls.jsonl"), first_polls);
    assert!(task_file.is_file());

    let fork = FakeAnthropic::answering(&["Fork reply."]);
    let mut fork = stream(
        command(&fork, "resume"),
        &["--resume", session, "--fork-session"],
    );
    send_prompt(&mut fork, "Use the fork.");
    assert_eq!(fork.until("result")["result"], "Fork reply.");
    fork.finish();
    assert_eq!(count("polls.jsonl"), first_polls);
    assert!(task_file.is_file());

    let changed = FakeAnthropic::answering(&["The server configuration changed."]);
    let wrong = stream(command(&changed, "changed"), &["--resume", session]);
    assert_eq!(
        wrong.until("result")["result"],
        "The server configuration changed."
    );
    wrong.finish();
    assert!(
        changed.requests()[0]["messages"]
            .to_string()
            .contains("different connection settings")
    );
    assert_eq!(count("polls.jsonl"), first_polls);
    assert!(task_file.is_file());

    std::fs::write(workspace.path("release-report"), "").unwrap();
    let resumed = FakeAnthropic::answering(&["Export received."]);
    let restored = stream(command(&resumed, "resume"), &["--resume", session]);
    let mut delivered = false;
    loop {
        let frame = restored.event();
        if frame["subtype"] == "task_notification" {
            assert_eq!(frame["task_id"], task_id);
            assert_eq!(frame["tool_use_id"], "export");
            assert_eq!(frame["status"], "completed");
            delivered = true;
        }
        if frame["type"] == "result" {
            assert_eq!(frame["result"], "Export received.");
            break;
        }
    }
    assert!(delivered);
    restored.finish();
    assert!(
        resumed.requests()[0]["messages"]
            .to_string()
            .contains("Recovered the export")
    );
    assert_eq!(count("polls.jsonl"), first_polls + 1);
    assert_eq!(count("initial.jsonl"), 1);
    assert_eq!(count("cancels.jsonl"), 0);
    assert!(!task_file.exists());
}

#[test]
fn terminal_mcp_server_task_follows_the_current_conversation_after_resume() {
    for finish_after_switch in [true, false] {
        check_mcp_task_after_session_switch(finish_after_switch);
    }
}

fn check_mcp_task_after_session_switch(finish_after_switch: bool) {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    let release_on_restart = if finish_after_switch {
        r#"
if [ -f server-started ]; then touch release-report; fi
touch server-started
"#
    } else {
        ""
    };
    std::fs::write(
        &script,
        format!("{release_on_restart}{MCP_SERVER_TASK_FIXTURE}"),
    )
    .unwrap();
    let origin = workspace.path("origin.jsonl");
    let destination = workspace.path("destination.jsonl");
    save_focus_fixture(&destination, &workspace);
    let config =
        json!({"mcpServers":{"fixture":{"command":"sh","args":[script,"resume"]}}}).to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("export", "mcp__fixture__lookup", json!({}))]),
        reply("Export started in the original conversation.", "end_turn"),
        reply("Export received in the resumed conversation.", "end_turn"),
    ]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .env("TERM", "xterm")
            .env("CLAUDE_AX_SCREEN_READER", "0")
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("MCP_CONNECTION_NONBLOCKING", "0")
            .env("MCP_PROTOCOL_NEGOTIATION", "auto")
            .env("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS", "120000")
            .args([
                "--trust-project-instructions",
                "--strict-mcp-config",
                "--mcp-config",
                &config,
                "--allowedTools=mcp__fixture__lookup",
            ]);
        command
    };
    let prompt = "Enter send";
    let switch_marker = if finish_after_switch {
        "Export received in the resumed conversation."
    } else {
        "anthropic / claude-sonnet-5-5"
    };
    let resume = format!("/resume {}\r", destination.display());
    let steps = [
        (prompt, "Export the original report.\r"),
        ("Export started in the original conversation.", ""),
        (prompt, resume.as_str()),
        (switch_marker, ""),
        (prompt, "/exit\r"),
    ];
    let output = terminal_sequence_with_stdout(
        command(),
        &[
            "--session",
            origin.to_str().unwrap(),
            "--model",
            "claude-opus-5-5",
        ],
        &steps,
        true,
    );
    let terminal = text(&output).1;
    assert!(output.status.success(), "{terminal}");
    assert!(!terminal.contains("Cannot open session"), "{terminal}");
    let stored = origin.with_file_name("origin.jsonl.mcp-tasks");
    if !finish_after_switch {
        assert_eq!(server.requests().len(), 2, "{terminal}");
        let saved =
            std::fs::read_dir(&stored).unwrap_or_else(|error| panic!("{error}\n{terminal}"));
        assert_eq!(saved.count(), 1, "{terminal}");
        assert!(
            !destination
                .with_file_name("destination.jsonl.mcp-tasks")
                .exists()
        );
        std::fs::write(workspace.path("release-report"), "").unwrap();
        let output = terminal_sequence_with_stdout(
            command(),
            &["--resume", origin.to_str().unwrap()],
            &[
                ("Export received in the resumed conversation.", ""),
                (prompt, "/exit\r"),
            ],
            true,
        );
        assert!(output.status.success(), "{}", text(&output).1);
    }
    let requests = server.requests();
    assert_eq!(requests.len(), 3, "{terminal}");
    let messages = requests[2]["messages"].to_string();
    assert!(messages.contains("Recovered the export"), "{messages}");
    assert_eq!(
        messages.contains("Export the original report."),
        !finish_after_switch,
        "{messages}"
    );
    assert_eq!(
        std::fs::read_to_string(&destination)
            .unwrap()
            .contains("Recovered the export"),
        finish_after_switch
    );
    assert_eq!(
        std::fs::read_to_string(&origin)
            .unwrap()
            .contains("Recovered the export"),
        !finish_after_switch
    );
    assert_eq!(std::fs::read_dir(stored).unwrap().count(), 0);
    assert_eq!(
        std::fs::read_to_string(workspace.path("initial.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert!(!workspace.path("cancels.jsonl").exists());
}

#[test]
fn sdk_mcp_server_task_keeps_tracking_after_clear() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_SERVER_TASK_FIXTURE).unwrap();
    let config =
        json!({"mcpServers":{"fixture":{"command":"sh","args":[script,"resume"]}}}).to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("export", "mcp__fixture__lookup", json!({}))]),
        reply("Export started.", "end_turn"),
        reply("Export arrived in the new conversation.", "end_turn"),
    ]);
    let child = noa_code_command(Some(&server), None)
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("DISABLE_COMPACT", "1")
        .env("MCP_PROTOCOL_NEGOTIATION", "auto")
        .env("CLAUDE_AUTO_BACKGROUND_TASKS", "1")
        .env("XDG_STATE_HOME", &workspace.0)
        .current_dir(&workspace.0)
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--allowedTools=mcp__fixture__lookup",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stream = PrintStream::attach(child);
    stream.send(json!({"type":"user","message":{"role":"user","content":"Export the report."}}));
    let first = stream.until("result");
    assert_eq!(first["result"], "Export started.");
    stream.send(json!({"type":"user","message":{"role":"user","content":"/clear"}}));
    let cleared = stream.until("result");
    assert_ne!(cleared["session_id"], first["session_id"]);
    assert!(!workspace.path("cancels.jsonl").exists());
    std::fs::write(workspace.path("release-report"), "").unwrap();
    assert_eq!(
        stream.until("result")["result"],
        "Export arrived in the new conversation."
    );
    stream.finish();
    let requests = server.requests();
    let delivered = requests[2]["messages"].to_string();
    assert!(delivered.contains("Recovered the export"), "{delivered}");
    assert!(!delivered.contains("Export the report."), "{delivered}");
    assert!(!workspace.path("cancels.jsonl").exists());
}
