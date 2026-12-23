use crate::support::cli::noa_code;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::private;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::workspace::Workspace;
use serde_json::Value;

#[test]
fn print_requires_a_resume_target() {
    let output = noa_code(None, &["-p", "--resume"], "");
    assert!(!output.status.success());
    assert!(
        text(&output)
            .1
            .contains("--resume requires a session ID or name")
    );
}

#[test]
fn print_json_returns_the_result_and_its_resumable_id() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["First response.", "Resumed response."]);
    let run = |args: &[&str]| {
        let output = noa_code_in_state(Some(&server), args, "", None, Some(&storage.0));
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stderr}");
        serde_json::from_str::<Value>(&stdout).unwrap()
    };
    let result = run(&[
        "-p",
        "--output-format",
        "json",
        "--cwd",
        workspace.0.to_str().unwrap(),
        "first task",
    ]);
    assert_eq!(result["type"], "result");
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["result"], "First response.");
    assert_eq!(result["is_error"], false);
    assert_eq!(result["num_turns"], 1);
    assert!(result["duration_ms"].as_u64().is_some());
    let id = result["session_id"].as_str().unwrap();
    assert!(private(
        &storage.path(&format!("noa-code/sessions/{id}/print.jsonl"))
    ));
    let result = run(&["-p", "--output-format", "json", "-r", id, "second task"]);
    assert_eq!(result["session_id"], id);
    assert_eq!(result["result"], "Resumed response.");
}

#[test]
fn print_verbose_json_contains_the_init_assistant_and_result_messages() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["Answer."]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--verbose",
            "--output-format",
            "json",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "task",
        ],
        "",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    let events: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["subtype"], "init");
    assert_eq!(events[1]["type"], "assistant");
    assert_eq!(events[1]["message"]["content"][0]["text"], "Answer.");
    assert_eq!(events[2]["type"], "result");
}

#[test]
fn print_stream_json_includes_deltas_and_complete_messages_in_order() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["Answer."]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--verbose",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "task",
        ],
        "",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    let events = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(events.len(), 4, "{events:?}");
    assert_eq!(events[0]["subtype"], "init");
    assert_eq!(events[1]["type"], "stream_event");
    assert_eq!(events[1]["event"]["delta"]["text"], "Answer.");
    assert_eq!(events[2]["type"], "assistant");
    assert_eq!(events[3]["type"], "result");
    assert!(
        events
            .iter()
            .all(|event| event["session_id"] == events[0]["session_id"])
    );
}
