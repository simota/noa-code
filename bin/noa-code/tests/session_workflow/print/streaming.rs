use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::Duration;

#[test]
fn print_tasks_reports_the_empty_queue_without_a_model() {
    for command in ["/tasks", "/bashes"] {
        let output = noa_code(None, &["-p", "--output-format", "json", "--", command], "");
        assert!(output.status.success(), "{}", text(&output).1);
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            result["result"],
            "No background tasks in this conversation."
        );
    }
}

#[test]
fn streamed_print_replies_before_eof_and_keeps_one_conversation() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["First answer.", "Second answer."]);
    let mut stream = PrintStream::start(&workspace, &server);
    stream.send(json!({
            "type": "control_request",
            "request_id": "init",
            "request": { "subtype": "initialize", "hooks": null },
    }));
    assert_eq!(stream.event()["response"]["subtype"], "success");

    let mut results = Vec::new();
    for (uuid, content, answer) in [
        (
            "550e8400-e29b-41d4-a716-446655440000",
            json!("first prompt"),
            "First answer.",
        ),
        (
            "550e8400-e29b-41d4-a716-446655440001",
            json!([{"type":"text","text":"second prompt"}]),
            "Second answer.",
        ),
    ] {
        stream.send(stream_user(uuid, content.clone()));
        let mut acknowledged = false;
        loop {
            let event = stream.event();
            if event["isReplay"] == true {
                assert_eq!(event["uuid"], uuid);
                assert_eq!(event["message"]["content"], content);
                acknowledged = true;
            }
            if event["type"] == "result" {
                assert!(acknowledged);
                assert_eq!(event["result"], answer);
                assert_eq!(event["user_message_uuid"], uuid);
                assert_eq!(event["num_turns"], 1);
                results.push(event);
                break;
            }
        }
    }
    stream.finish();
    assert_eq!(results[0]["session_id"], results[1]["session_id"]);
    let requests = server.requests();
    let users = user_texts(&requests[1]);
    assert_eq!(users.len(), 2);
    assert!(users[0].ends_with("\n\nfirst prompt"));
    assert_eq!(users[1], "second prompt");
    assert_eq!(
        requests[1]["messages"][1]["content"][0]["text"],
        "First answer."
    );
}

#[test]
fn streamed_interrupt_stops_a_live_response_and_runs_the_queued_turn() {
    let workspace = Workspace::new();
    let (release, wait) = std::sync::mpsc::channel();
    let partial = reply("Starting.", "end_turn");
    let partial = partial.split_once("event: content_block_stop").unwrap().0;
    let mut wait = Some(wait);
    let server = FakeAnthropic::serving_with(
        vec![partial.into(), reply("Continued.", "end_turn")],
        move || {
            if let Some(wait) = wait.take() {
                wait.recv_timeout(Duration::from_secs(10)).unwrap();
            }
        },
    );
    let mut stream = PrintStream::start(&workspace, &server);
    let first_id = "550e8400-e29b-41d4-a716-446655440000";
    let queued_id = "550e8400-e29b-41d4-a716-446655440001";
    stream.send(stream_user(first_id, json!("start a response")));
    assert_eq!(
        stream.until("system")["capabilities"],
        json!([
            "interrupt_receipt_v1",
            "interrupt_cancel_queued_v1",
            "mcp_read_resource_v1",
            "mcp_tool_ui_meta_v1",
            "ask_user_question_unanswered_v1",
            "reload_plugins_refuse_if_busy_v1"
        ])
    );
    assert_eq!(
        stream.until("stream_event")["event"]["delta"]["text"],
        "Starting."
    );
    stream.send(stream_user(queued_id, json!("answer this instead")));
    stream.send(json!({
        "type": "control_request",
        "request_id": "cut",
        "request": { "subtype": "interrupt" },
    }));
    let control = stream.until("control_response");
    assert_eq!(control["response"]["request_id"], "cut");
    assert_eq!(control["response"]["subtype"], "success");
    assert_eq!(
        control["response"]["response"]["still_queued"],
        json!([queued_id])
    );
    let cancelled = stream.until("result");
    assert_eq!(cancelled["subtype"], "error_during_execution");
    assert_eq!(cancelled["user_message_uuid"], first_id);

    release.send(()).unwrap();
    let continued = stream.until("result");
    assert_eq!(continued["session_id"], cancelled["session_id"]);
    assert_eq!(continued["user_message_uuid"], queued_id);
    assert_eq!(continued["result"], "Continued.");
    stream.finish();
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["messages"][0], requests[0]["messages"][0]);
    let user = user_texts(&requests[1]);
    assert!(user.last().unwrap().ends_with("answer this instead"));
    assert!(
        user.last()
            .unwrap()
            .contains(noa_code_agent::INTERRUPTED_TURN_CONTEXT)
    );
}

#[test]
fn json_schema_validates_tool_attempts_and_returns_a_typed_answer() {
    let workspace = Workspace::new();
    let schema =
        json!({"type":"object","required":["count"],"properties":{"count":{"type":"integer"}}});
    let schema_arg = schema.to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("wrong", "StructuredOutput", json!({"count":"three"}))]),
        tool_batch([("right", "StructuredOutput", json!({"count":3}))]),
    ]);
    let out = noa_code_in_state(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--output-format",
            "json",
            "--json-schema",
            &schema_arg,
            "Count the items.",
            "--tools",
            "",
        ],
        "",
        None,
        Some(&workspace.0),
    );
    assert!(out.status.success(), "{}", text(&out).1);
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["structured_output"], json!({"count":3}));
    assert_eq!(result["num_turns"], 2);
    let requests = server.requests();
    let tools = requests[0]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "StructuredOutput");
    assert_eq!(tools[0]["input_schema"], schema);
    let failed = &requests[1]["messages"][2]["content"][0];
    assert_eq!(failed["tool_use_id"], "wrong");
    assert_eq!(failed["is_error"], true);

    let id = result["session_id"].as_str().unwrap();
    let journal = workspace.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let session = noa_code_agent::Session::read(&journal).unwrap();
    assert_eq!(session.completed_report.as_deref(), Some("{\"count\":3}"));
    assert!(
        !session
            .config
            .system
            .contains("Submit the final answer using StructuredOutput")
    );
}

#[test]
fn max_structured_output_retries_caps_failed_schema_attempts() {
    let workspace = Workspace::new();
    let schema =
        json!({"type":"object","required":["count"],"properties":{"count":{"type":"integer"}}});
    let schema_arg = schema.to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("first", "StructuredOutput", json!({"count":"one"}))]),
        tool_batch([("second", "StructuredOutput", json!({"count":"two"}))]),
        tool_batch([("third", "StructuredOutput", json!({"count":3}))]),
    ]);
    let config = Workspace::new();
    let out = noa_code_command(Some(&server), None)
        .env("XDG_CONFIG_HOME", &config.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("MAX_STRUCTURED_OUTPUT_RETRIES", "2")
        .args([
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--output-format",
            "json",
            "--json-schema",
            &schema_arg,
            "Count the items.",
            "--tools",
            "",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success(), "{}", text(&out).0);
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["subtype"], "error_max_structured_output_retries");
    assert!(result.get("structured_output").is_none_or(Value::is_null));
    assert_eq!(server.requests().len(), 2);
}
