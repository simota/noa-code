use crate::support::cli::noa_code;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::replies::reply;
use crate::support::replies::sse_reply;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

#[test]
fn print_advisor_replays_a_paused_call_and_keeps_its_result_on_resume() {
    let workspace = Workspace::new();
    let session = workspace.path("conversation.jsonl");
    let call = json!({"type":"server_tool_use","id":"srvtoolu_review","name":"advisor","input":{}});
    let result = json!({
        "type":"advisor_tool_result","tool_use_id":"srvtoolu_review",
        "content":{"type":"advisor_redacted_result","encrypted_content":"fixture_advice"}
    });
    let server = FakeAnthropic::serving(vec![
        sse_reply(&[
            json!({"type":"content_block_start","index":0,"content_block":call}),
            json!({"type":"content_block_delta","index":0,"delta":{
                "type":"input_json_delta","partial_json":"{}"
            }}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"pause_turn"}}),
            json!({"type":"message_stop"}),
        ]),
        sse_reply(&[
            json!({"type":"content_block_start","index":0,"content_block":result}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{
                "type":"text","text":"Reviewed response."
            }}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ]),
        reply("Follow-up response.", "end_turn"),
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--model",
            "sonnet",
            "--advisor",
            "opus",
            "--settings",
            r#"{"advisorModel":"sonnet"}"#,
            "--session",
            session.to_str().unwrap(),
            "Review the design",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(text(&output).0.trim(), "Reviewed response.");
    let saved = std::fs::read(&session).unwrap();
    let output = noa_code(
        Some(&server),
        &["-p", "--resume", session.to_str().unwrap(), "Follow up"],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(text(&output).0.trim(), "Follow-up response.");
    assert!(std::fs::read(&session).unwrap().starts_with(&saved));
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let tool = json!({"type":"advisor_20260301","name":"advisor","model":"claude-opus-5-5"});
    for request in &requests[..2] {
        assert!(request["tools"].as_array().unwrap().contains(&tool));
    }
    assert_eq!(requests[1]["messages"].as_array().unwrap().len(), 2);
    assert_eq!(requests[1]["messages"][1]["content"], json!([call]));
    assert_eq!(requests[2]["messages"][1]["content"], json!([call]));
    assert_eq!(requests[2]["messages"][2]["content"][0], result);
    assert!(!requests[2]["tools"].as_array().unwrap().contains(&tool));
}

#[test]
fn print_advisor_resumes_the_original_model_after_the_setting_changes() {
    let workspace = Workspace::new();
    let session = workspace.path("advisor.jsonl");
    let call =
        json!({"type":"server_tool_use","id":"srvtoolu_resume_review","name":"advisor","input":{}});
    let advice = json!({"type":"advisor_tool_result","tool_use_id":"srvtoolu_resume_review",
        "content":{"type":"advisor_result","text":"The draft is ready."}});
    let (release, waiting) = std::sync::mpsc::channel();
    let first = FakeAnthropic::serving_with(
        vec![sse_reply(&[
            json!({"type":"content_block_start","index":0,"content_block":call}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"pause_turn"}}),
            json!({"type":"message_stop"}),
        ])],
        move || waiting.recv_timeout(Duration::from_secs(12)).unwrap(),
    );
    let mut stream = PrintStream::start_with(
        &workspace,
        &first,
        &[
            "--model",
            "claude-sonnet-4-6",
            "--advisor",
            "claude-opus-4-8",
            "--session",
            session.to_str().unwrap(),
        ],
    );
    stream.send(json!({"type":"user","message":{"role":"user","content":"Review the draft."}}));
    let pending = stream.until("assistant");
    assert_eq!(pending["message"]["content"], json!([call]));
    stream.child.kill().unwrap();
    stream.child.wait().unwrap();
    release.send(()).unwrap();
    let before = std::fs::read(&session).unwrap();

    let server = FakeAnthropic::serving(vec![
        sse_reply(&[
            json!({"type":"content_block_start","index":0,"content_block":advice}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":"Review completed."}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ]),
        reply("Follow-up completed.", "end_turn"),
    ]);
    let run = |path: &Path, args: &[&str]| {
        let mut flags = vec![
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--resume",
            path.to_str().unwrap(),
            "--advisor",
            "claude-opus-5-5",
        ];
        flags.extend_from_slice(args);
        noa_code(Some(&server), &flags, "")
    };
    for settings in [
        r#"{"availableModels":["claude-sonnet-4-6","claude-opus-5-5"]}"#,
        r#"{"env":{"CLAUDE_CODE_DISABLE_ADVISOR_TOOL":"1"}}"#,
    ] {
        let restricted = workspace.path("restricted.jsonl");
        std::fs::copy(&session, &restricted).unwrap();
        let refused = run(&restricted, &["--settings", settings]);
        assert!(!refused.status.success(), "{:?}", text(&refused));
        assert!(
            text(&refused).1.contains("An advisor call is pending"),
            "{:?}",
            text(&refused)
        );
        assert!(server.requests().is_empty());
    }
    let resumed = run(&session, &[]);
    assert!(resumed.status.success(), "{}", text(&resumed).1);
    assert_eq!(text(&resumed).0.trim(), "Review completed.");
    let followup = run(&session, &["Check the revision."]);
    assert!(followup.status.success(), "{}", text(&followup).1);
    assert_eq!(text(&followup).0.trim(), "Follow-up completed.");
    assert!(std::fs::read(&session).unwrap().starts_with(&before));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["messages"].as_array().unwrap().len(), 2);
    assert_eq!(requests[0]["messages"][1]["content"], json!([call]));
    assert_eq!(requests[1]["messages"][2]["content"][0], advice);
    for (request, model) in requests.iter().zip(["claude-opus-4-8", "claude-opus-5-5"]) {
        let tool = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["type"] == "advisor_20260301")
            .unwrap();
        assert_eq!(tool["model"], model);
    }
}

#[test]
fn advisor_tool_changes_preserve_signed_thinking_across_resume_until_compaction() {
    let workspace = Workspace::new();
    let session = workspace.path("advisor-thinking.jsonl");
    let thinking = json!({"type":"thinking","thinking":"Review the draft.","signature":"fixture-thinking-signature"});
    let server = FakeAnthropic::serving(vec![
        sse_reply(&[
            json!({"type":"content_block_start","index":0,"content_block":thinking}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":"Initial review."}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ]),
        reply("Second review.", "end_turn"),
        reply("Reviewed without Advisor.", "end_turn"),
        reply("Resumed review.", "end_turn"),
        reply("The review was completed.", "end_turn"),
        reply("Review after compaction.", "end_turn"),
    ]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--model",
            "claude-sonnet-4-6",
            "--advisor",
            "claude-opus-4-8",
            "--session",
            session.to_str().unwrap(),
        ],
    );
    let mut send = |text: &str| {
        stream.send(json!({"type":"user","message":{"role":"user","content":text}}));
        let result = stream.until("result");
        assert_eq!(result["is_error"], false, "{result}");
        result
    };
    assert_eq!(send("Review.")["result"], "Initial review.");
    assert_eq!(send("Continue.")["result"], "Second review.");
    send("/advisor off");
    assert_eq!(
        send("Finish the review.")["result"],
        "Reviewed without Advisor."
    );
    stream.finish();

    let initial = std::fs::read(&session).unwrap();
    let saved = noa_code_agent::Session::read(&session).unwrap();
    assert!(saved.messages.last().unwrap().blocks.iter().any(|block| {
        matches!(block, noa_code_core::Block::AdvisorThinkingBinding(binding)
            if binding.model.is_none() && binding.drop_mismatched)
    }));
    let resume = |prompt| {
        let output = noa_code(
            Some(&server),
            &[
                "-p",
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--resume",
                session.to_str().unwrap(),
                "--advisor",
                "claude-opus-4-8",
                prompt,
            ],
            "",
        );
        assert!(output.status.success(), "{}", text(&output).1);
        text(&output).0
    };
    assert_eq!(resume("Review the revision.").trim(), "Resumed review.");
    resume("/compact");
    assert_eq!(
        resume("Review the new draft.").trim(),
        "Review after compaction."
    );
    assert!(std::fs::read(&session).unwrap().starts_with(&initial));

    let requests = server.requests();
    assert_eq!(requests.len(), 6);
    let drop_mismatch = |request: &Value| {
        request["thinking"]["block_binding"]["prefix_mismatch_behavior"] == "drop_block"
    };
    let attaches_advisor = |request: &Value| {
        request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["type"] == "advisor_20260301")
    };
    assert!(attaches_advisor(&requests[1]));
    assert!(!attaches_advisor(&requests[2]));
    assert!(attaches_advisor(&requests[3]));
    assert!(drop_mismatch(&requests[2]), "{}", requests[2]["thinking"]);
    assert!(drop_mismatch(&requests[3]), "{}", requests[3]["thinking"]);
    for request in &requests[1..4] {
        assert_eq!(
            request["messages"][1]["content"],
            json!([thinking, {"type":"text","text":"Initial review."}])
        );
    }
    assert!(!drop_mismatch(&requests[5]));
}

#[test]
fn print_advisor_uses_the_setting_only_for_eligible_models() {
    let server = FakeAnthropic::answering(&["With advisor.", "Without advisor."]);
    for model in ["sonnet", "opus"] {
        let output = noa_code(
            Some(&server),
            &[
                "-p",
                "--no-session-persistence",
                "--model",
                model,
                "--settings",
                r#"{"advisorModel":"sonnet"}"#,
                "Review the design",
            ],
            "",
        );
        assert!(output.status.success(), "{}", text(&output).1);
    }
    let requests = server.requests();
    let tool = json!({"type":"advisor_20260301","name":"advisor","model":"claude-sonnet-5-5"});
    assert!(requests[0]["tools"].as_array().unwrap().contains(&tool));
    assert!(!requests[1]["tools"].as_array().unwrap().contains(&tool));
}

#[test]
fn print_advisor_warns_on_stderr_when_the_explicit_advisor_ranks_lower() {
    let server = FakeAnthropic::answering(&["First report.", "Second report."]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--no-session-persistence",
            "--model",
            "claude-opus-5-5",
            "--advisor",
            "claude-sonnet-5-5",
            "--output-format",
            "json",
            "Review the draft.",
        ],
        "",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(result["result"], "First report.");
    assert!(
        stderr.contains("\"claude-sonnet-5-5\" cannot advise \"claude-opus-5-5\""),
        "{stderr}"
    );

    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--no-session-persistence",
            "--model",
            "claude-opus-5-5",
            "--settings",
            r#"{"advisorModel":"sonnet"}"#,
            "Check again.",
        ],
        "",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stdout.trim(), "Second report.");
    assert!(!stderr.contains("cannot advise"), "{stderr}");
    for request in server.requests() {
        assert!(
            request["tools"]
                .as_array()
                .unwrap()
                .iter()
                .all(|tool| tool["type"] != "advisor_20260301")
        );
    }
}

#[test]
fn print_advisor_rejects_an_explicit_model_excluded_by_settings() {
    let output = noa_code(
        None,
        &[
            "-p",
            "--model",
            "sonnet",
            "--advisor",
            "opus",
            "--settings",
            r#"{"availableModels":["sonnet"]}"#,
            "Review the design",
        ],
        "",
    );
    assert!(!output.status.success());
    assert!(
        text(&output)
            .1
            .contains("Advisor model \"claude-opus-5-5\" is excluded"),
        "{}",
        text(&output).1
    );
}

#[test]
fn print_advisor_disable_setting_takes_precedence_over_the_flag() {
    let server = FakeAnthropic::answering(&["No advisor."]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--no-session-persistence",
            "--model",
            "sonnet",
            "--advisor",
            "opus",
            "--settings",
            r#"{"env":{"CLAUDE_CODE_DISABLE_ADVISOR_TOOL":"1"}}"#,
            "Review the design",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert!(
        requests[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool["name"] != "advisor")
    );
}

#[test]
fn print_advisor_retries_once_without_a_tool_rejected_by_the_gateway() {
    let body = json!({
        "type":"error",
        "error":{"type":"invalid_request_error","message":"Input tag 'advisor_20260301' is unsupported"}
    });
    let server = FakeAnthropic::serving(vec![
        format!(
            "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{body}"
        ),
        reply("First response.", "end_turn"),
        reply("Second response.", "end_turn"),
    ]);
    let input = format!(
        "{}\n{}\n",
        stream_user("a0000000-0000-4000-8000-000000000001", json!("Review")),
        stream_user("a0000000-0000-4000-8000-000000000002", json!("Follow up")),
    );
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--no-session-persistence",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--advisor",
            "opus",
        ],
        &input,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(text(&output).0.contains("First response."));
    assert!(text(&output).0.contains("Second response."));
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let tool = json!({"type":"advisor_20260301","name":"advisor","model":"claude-opus-5-5"});
    assert!(requests[0]["tools"].as_array().unwrap().contains(&tool));
    for request in &requests[1..] {
        assert!(!request["tools"].as_array().unwrap().contains(&tool));
    }
    assert_eq!(requests[0]["messages"], requests[1]["messages"]);
}
