use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::reply_with_usage;
use crate::support::replies::sse_reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn print_model_and_effort_commands_complete_without_a_provider() {
    let workspace = Workspace::new();
    let user = Workspace::new();
    for (prompt, command, expected) in [
        ("/model sonnet", "model", "claude-sonnet-5-5"),
        ("/effort high", "effort", "high"),
        ("/effort status", "effort", "low"),
    ] {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &user.0)
            .env("CLAUDE_CONFIG_DIR", &user.0)
            .env("CLAUDE_CODE_EFFORT_LEVEL", "low")
            .args(["-p", "--output-format", "json", prompt])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["local_command"], command);
        assert_eq!(result["num_turns"], 0);
        assert!(result["result"].as_str().unwrap().contains(expected));
    }
    assert!(!user.path("settings.json").exists());
}

#[test]
fn print_autocompact_reports_the_environment_override_without_a_provider() {
    let workspace = Workspace::new();
    let response = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--model",
            "sonnet",
            "--autocompact",
            "350k",
            "--settings",
            r#"{"autoCompactWindow":250000,"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"300k"}}"#,
            "/autocompact 500k",
        ],
        "",
    );
    assert!(response.status.success(), "{}", text(&response).1);
    let transcript = text(&response).0;
    assert!(transcript.contains("CLAUDE_CODE_AUTO_COMPACT_WINDOW"));
    assert!(transcript.contains("300000 tokens (trigger: 267000)"));
}

#[test]
fn the_launch_compaction_window_reaches_the_anthropic_request() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["Done."]);
    let response = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--model",
            "sonnet",
            "--agent",
            "reviewer",
            "--agents",
            r#"{"reviewer":{"description":"Review","prompt":"Review code.","autoCompactWindow":100000}}"#,
            "--autocompact",
            "300k",
            "--settings",
            r#"{"autoCompactWindow":250000}"#,
            "Do a short task",
        ],
        "",
    );
    assert!(response.status.success(), "{}", text(&response).1);
    assert_eq!(
        server.requests()[0]["context_management"]["edits"][0]["trigger"],
        json!({"type":"input_tokens","value":267000})
    );
}

#[test]
fn print_auto_compaction_uses_the_previous_turns_usage_after_resume() {
    let workspace = Workspace::new();
    let path = workspace.path("auto.jsonl");
    let server = FakeAnthropic::serving(vec![
        reply_with_usage(
            "Earlier answer.",
            "end_turn",
            json!({
                "input_tokens": 120000, "cache_read_input_tokens": 10000, "output_tokens": 350,
            }),
        ),
        sse_reply(&[
            json!({"type":"message_start","message":{"usage":{"input_tokens":20000}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"compaction","content":"Saved summary."}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"compaction"}}),
            json!({"type":"message_stop"}),
        ]),
        reply("Done.", "end_turn"),
    ]);
    let path_str = path.to_str().unwrap();
    let start = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--session",
            path_str,
            "Earlier question",
        ],
        "",
    );
    assert!(start.status.success(), "{}", text(&start).1);
    let prefix = std::fs::read(&path).unwrap();
    let resumed = noa_code(
        Some(&server),
        &[
            "-p",
            "--resume",
            path_str,
            "--output-format",
            "stream-json",
            "--verbose",
            "Next question",
        ],
        "",
    );
    assert!(resumed.status.success(), "{}", text(&resumed).1);
    let events: Vec<Value> = text(&resumed)
        .0
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let boundary = events
        .iter()
        .filter(|event| event["subtype"] == "compact_boundary")
        .collect::<Vec<_>>();
    assert_eq!(boundary.len(), 1);
    assert_eq!(
        boundary[0]["compact_metadata"],
        json!({"trigger":"auto","pre_tokens":130350})
    );
    assert_eq!(events.last().unwrap()["result"], "Done.");
    let after = std::fs::read(&path).unwrap();
    assert!(after.starts_with(&prefix) && after.len() > prefix.len());
    let requests = server.requests();
    assert_eq!(
        requests[2]["messages"].as_array().unwrap().last().unwrap()["content"][0],
        json!({"type":"compaction","content":"Saved summary."})
    );
}

#[test]
fn a_subagent_uses_its_own_window_cap_and_the_sessions_percentage_override() {
    let workspace = Workspace::new();
    std::fs::create_dir_all(workspace.path(".claude/agents")).unwrap();
    std::fs::write(
        workspace.path(".claude/agents/log-reader.md"),
        "---\nname: log-reader\ndescription: Read logs\nautoCompactWindow: 180000\n---\nInspect logs.",
    )
    .unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "launch",
            "Agent",
            json!({"description":"Inspect logs","subagent_type":"log-reader","prompt":"Look for errors"}),
        )]),
        reply("Child report.", "end_turn"),
        reply("Done.", "end_turn"),
    ]);
    let response = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--tools=Agent",
            "--model",
            "sonnet",
            "--autocompact",
            "500k",
            "--settings",
            r#"{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"300k","CLAUDE_AUTOCOMPACT_PCT_OVERRIDE":"50"}}"#,
            "Find errors",
        ],
        "",
    );
    assert!(response.status.success(), "{}", text(&response).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[0]["context_management"]["edits"][0]["trigger"]["value"],
        140_000
    );
    assert_eq!(
        requests[1]["context_management"]["edits"][0]["trigger"]["value"],
        80_000
    );
    assert_eq!(
        requests[2]["context_management"],
        requests[0]["context_management"]
    );
}
