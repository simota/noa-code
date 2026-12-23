use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::stream_user;
use crate::support::replies::reply;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn print_uses_the_highest_selected_model_setting() {
    let workspace = Workspace::new();
    let user = Workspace::new();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    std::fs::write(user.path("settings.json"), r#"{"model":"user-model"}"#).unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        r#"{"model":"project-model"}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.path(".claude/settings.local.json"),
        r#"{"model":"local-model"}"#,
    )
    .unwrap();
    std::fs::write(workspace.path("flags.json"), r#"{"model":"flag-model"}"#).unwrap();
    for (args, environment, expected) in [
        (vec![], None, "local-model"),
        (
            vec!["--setting-sources", "user,project"],
            None,
            "project-model",
        ),
        (vec!["--setting-sources", "user"], None, "user-model"),
        (
            vec!["--setting-sources", "", "--settings", "flags.json"],
            None,
            "flag-model",
        ),
        (
            vec!["--settings", r#"{"model":"flag-model"}"#],
            Some("environment-model"),
            "environment-model",
        ),
        (
            vec![
                "--model",
                "sonnet",
                "--settings",
                r#"{"model":"flag-model"}"#,
            ],
            Some("environment-model"),
            "claude-sonnet-5-5",
        ),
    ] {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &user.0)
            .env("CLAUDE_CONFIG_DIR", &user.0);
        if let Some(model) = environment {
            command.env("ANTHROPIC_MODEL", model);
        }
        let output = command
            .args([
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "/context",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        let line = text(&output).0.lines().next().unwrap().to_owned();
        let init: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(init["model"], expected);
    }
}

#[test]
fn print_fallback_keeps_the_primary_model_until_a_request_fails() {
    let workspace = Workspace::new();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--model",
            "primary-model",
            "--fallback-model",
            "sonnet,haiku",
            "--output-format",
            "stream-json",
            "--verbose",
            "/context",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let (stdout, _) = text(&output);
    let init: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    assert_eq!(init["model"], "primary-model");
    assert!(!stdout.contains("model_fallback"));
}

#[test]
fn streamed_fallback_switches_in_order_and_resets_at_the_next_turn() {
    let workspace = Workspace::new();
    let service_error = |status, kind, message| {
        let body = json!({"type":"error","error":{"type":kind,"message":message}});
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{body}"
        )
    };
    let server = FakeAnthropic::serving(vec![
        service_error("529 Overloaded", "overloaded_error", "busy"),
        service_error(
            "404 Not Found",
            "not_found_error",
            "model: claude-sonnet-5-5",
        ),
        reply("Answer from Haiku.", "end_turn"),
        reply("Answer from primary.", "end_turn"),
    ]);
    let input = format!(
        "{}\n{}\n",
        stream_user("550e8400-e29b-41d4-a716-446655440000", json!("first task")),
        stream_user("550e8400-e29b-41d4-a716-446655440001", json!("next task")),
    );
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--model",
            "primary-model",
            "--settings",
            r#"{"fallbackModel":["file-model"]}"#,
            "--fallback-model",
            "sonnet, haiku",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--tools",
            "",
        ],
        &input,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let (stdout, _) = text(&output);
    let events = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let switches = events
        .iter()
        .filter(|event| event["subtype"] == "model_fallback")
        .map(|event| {
            (
                event["from_model"].as_str().unwrap(),
                event["to_model"].as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        switches,
        [
            ("primary-model", "claude-sonnet-5-5"),
            ("claude-sonnet-5-5", "claude-haiku-5-5")
        ]
    );
    let replies = events
        .iter()
        .filter(|event| event["type"] == "assistant")
        .map(|event| event["message"]["model"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(replies, ["claude-haiku-5-5", "primary-model"]);
    let requests = server.requests();
    assert_eq!(
        requests
            .iter()
            .map(|request| request["model"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "primary-model",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "primary-model"
        ]
    );
    assert_eq!(requests[0]["messages"], requests[1]["messages"]);
    assert_eq!(requests[1]["messages"], requests[2]["messages"]);
    assert_eq!(
        requests[3]["messages"][1]["content"][0]["text"],
        "Answer from Haiku."
    );
}
