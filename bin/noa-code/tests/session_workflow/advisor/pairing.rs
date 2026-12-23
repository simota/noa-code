use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::sse_reply;
use crate::support::replies::tool_batch;
use crate::support::session_fixtures::advisor_pairing_error;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::process::Stdio;

#[test]
fn sdk_advisor_pairing_rejection_is_retried_and_reset_by_compact_and_clear() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        advisor_pairing_error("claude-opus-4-8"),
        reply("Reviewed the draft.", "end_turn"),
        reply("Reviewed the revision.", "end_turn"),
        reply("The draft was reviewed twice.", "end_turn"),
        advisor_pairing_error("claude-opus-5-5"),
        reply("Continued the review.", "end_turn"),
        reply("Started a new review.", "end_turn"),
    ]);
    let child = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--model",
            "claude-sonnet-4-6",
            "--advisor",
            "claude-opus-4-8",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stream = PrintStream::attach(child);
    let mut send = |text: &str| {
        stream.send(json!({"type":"user","message":{"role":"user","content":text}}));
        let result = stream.until("result");
        assert_eq!(result["is_error"], false, "{result}");
        result
    };
    assert_eq!(send("Review the draft.")["result"], "Reviewed the draft.");
    assert!(
        send("/advisor claude-opus-5-5")["result"]
            .as_str()
            .unwrap()
            .contains("Advisor set to claude-opus-5-5")
    );
    assert_eq!(
        send("Review the revision.")["result"],
        "Reviewed the revision."
    );
    send("/compact");
    assert_eq!(
        send("Continue the review.")["result"],
        "Continued the review."
    );
    send("/clear");
    assert_eq!(send("Review the draft.")["result"], "Started a new review.");
    stream.finish();

    let requests = server.requests();
    assert_eq!(requests.len(), 7);
    let advisors = requests
        .iter()
        .map(|request| {
            request["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["type"] == "advisor_20260301")
                .and_then(|tool| tool["model"].as_str())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        advisors,
        [
            Some("claude-opus-4-8"),
            None,
            None,
            None,
            Some("claude-opus-5-5"),
            None,
            Some("claude-opus-5-5")
        ]
    );
    assert_eq!(requests[0]["messages"], requests[1]["messages"]);
    assert_eq!(requests[4]["messages"], requests[5]["messages"]);
    assert!(
        !requests[6]["messages"]
            .to_string()
            .contains("Reviewed the revision.")
    );
}

#[test]
fn print_advisor_pairing_rejection_survives_resume_until_compaction() {
    let workspace = Workspace::new();
    let path = workspace.path("advisor.jsonl");
    let server = FakeAnthropic::serving(vec![
        advisor_pairing_error("claude-opus-4-8"),
        reply("Initial review.", "end_turn"),
        reply("Resumed review.", "end_turn"),
        reply("The design review is complete.", "end_turn"),
        reply("Review after compaction.", "end_turn"),
    ]);
    let run = |launch, advisor, prompt| {
        let output = noa_code(
            Some(&server),
            &[
                "-p",
                "--model",
                "claude-sonnet-4-6",
                "--advisor",
                advisor,
                launch,
                path.to_str().unwrap(),
                prompt,
            ],
            "",
        );
        assert!(output.status.success(), "{}", text(&output).1);
        output
    };
    assert_eq!(
        text(&run("--session", "claude-opus-4-8", "Review."))
            .0
            .trim(),
        "Initial review."
    );
    let initial = std::fs::read(&path).unwrap();
    assert_eq!(
        text(&run("--resume", "claude-opus-5-5", "Continue."))
            .0
            .trim(),
        "Resumed review."
    );
    assert!(std::fs::read(&path).unwrap().starts_with(&initial));
    run("--resume", "claude-opus-5-5", "/compact");
    assert_eq!(
        text(&run("--resume", "claude-opus-5-5", "Finish."))
            .0
            .trim(),
        "Review after compaction."
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    let advisors: Vec<_> = requests
        .iter()
        .map(|request| {
            request["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["type"] == "advisor_20260301")
                .and_then(|tool| tool["model"].as_str())
        })
        .collect();
    assert_eq!(
        advisors,
        [
            Some("claude-opus-4-8"),
            None,
            None,
            None,
            Some("claude-opus-5-5")
        ]
    );
}

#[test]
fn interactive_model_fork_keeps_advisor_rejection_until_its_own_compaction() {
    fn request_kind(request: &Value) -> &str {
        let messages = request["messages"].as_array().unwrap();
        if messages.iter().any(|message| {
            message["content"]
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "compaction"))
        }) {
            return "compacted fork";
        }
        let blocks = messages.last().unwrap()["content"].as_array().unwrap();
        if blocks
            .iter()
            .any(|block| block["tool_use_id"] == "launch-review-fork")
        {
            return "launch result";
        }
        blocks
            .iter()
            .rev()
            .find_map(|block| block["text"].as_str())
            .unwrap()
            .lines()
            .last()
            .unwrap()
    }

    let workspace = Workspace::new();
    let mut rejected = false;
    let server = FakeAnthropic::serving_requests(
        8,
        move |request| match request_kind(request) {
            "Start the review." => tool_batch([(
                "launch-review-fork",
                "Agent",
                json!({
                    "description":"Review draft","name":"draft-review","subagent_type":"fork",
                    "prompt":"Check the draft."
                }),
            )]),
            "launch result" => reply("Parent ready.", "end_turn"),
            "Check the draft." if !rejected => {
                rejected = true;
                advisor_pairing_error("claude-opus-4-8")
            }
            "Check the draft." => reply("Draft checked.", "end_turn"),
            "</task-notification>" => reply("Parent received the result.", "end_turn"),
            "Continue the draft." => sse_reply(&[
                json!({"type":"content_block_start","index":0,"content_block":{"type":"compaction","content":"Draft checked."}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"compaction"}}),
                json!({"type":"message_stop"}),
            ]),
            "compacted fork" => reply("Draft completed.", "end_turn"),
            other => panic!("Unexpected fork request {other:?}"),
        },
        || {},
    );
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let process = || {
        let mut process = noa_code_command(Some(&server), None);
        process
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &workspace.0);
        process
    };
    let flags = [
        "--trust-project-instructions",
        "--settings",
        r#"{"disableAgentView":true,"env":{"CLAUDE_CODE_FORK_SUBAGENT":"1"}}"#,
        "--model",
        "claude-sonnet-4-6",
        "--advisor",
        "claude-opus-4-8",
        "--allowedTools=Agent",
    ];
    let output = terminal_sequence_with_stdout(
        process(),
        &flags,
        &[
            ("Enter send", "Start the review.\r"),
            ("Parent ready.", ""),
            ("Parent received the result.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(screen.contains("Parent received the result."), "{screen}");
    let parent = std::fs::read_dir(workspace.path("noa-code/sessions"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("interactive.jsonl");
    let fork = std::fs::read_dir(workspace.path("noa-code/subagents"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let fork = std::fs::read_dir(fork)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension() == Some(OsStr::new("jsonl")))
        .unwrap();
    let before = std::fs::read(&fork).unwrap();
    let initial = noa_code_agent::Session::read(&fork).unwrap();

    let mut flags = flags.to_vec();
    flags.extend(["--resume", parent.to_str().unwrap()]);
    let output = terminal_sequence_with_stdout(
        process(),
        &flags,
        &[
            ("Enter send", "/tasks\r"),
            ("Earlier in this session", "\r"),
            ("Saved subagents", "\r"),
            ("Enter sends a follow-up", "\r"),
            ("Enter reply", "Continue the draft.\r"),
            ("Background subagent started.", ""),
            ("Parent received the result.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(screen.contains("Background task"), "{screen}");
    let after = std::fs::read(&fork).unwrap();
    assert!(after.starts_with(&before));
    let saved = noa_code_agent::Session::read(&fork).unwrap();
    assert!(saved.messages.iter().any(|message| {
        message
            .blocks
            .contains(&noa_code_core::Block::Text("Draft completed.".into()))
    }));
    assert!(!saved.context.advisor_pairing_rejected);
    assert!(
        !noa_code_agent::Session::read(&parent)
            .unwrap()
            .context
            .advisor_pairing_rejected
    );
    let requests = server.requests();
    let advisors = |kind| {
        requests
            .iter()
            .filter(|request| request_kind(request) == kind)
            .map(|request| {
                request["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|tool| tool["type"] == "advisor_20260301")
                    .and_then(|tool| tool["model"].as_str())
            })
            .collect::<Vec<_>>()
    };
    let configured = Some("claude-opus-4-8");
    assert_eq!(advisors("Check the draft."), [configured, None]);
    assert_eq!(advisors("</task-notification>"), [configured, configured]);
    assert_eq!(advisors("Continue the draft."), [None]);
    assert_eq!(advisors("compacted fork"), [configured]);
    assert!(initial.context.advisor_pairing_rejected);
}

#[test]
fn print_pending_advisor_pairing_rejection_keeps_the_call_in_history() {
    let call =
        json!({"type":"server_tool_use","id":"srvtoolu_pending","name":"advisor","input":{}});
    let server = FakeAnthropic::serving(vec![
        sse_reply(&[
            json!({"type":"content_block_start","index":0,"content_block":call}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"pause_turn"}}),
            json!({"type":"message_stop"}),
        ]),
        advisor_pairing_error("claude-opus-4-8"),
    ]);
    let workspace = Workspace::new();
    let session = workspace.path("conversation.jsonl");
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--model",
            "claude-sonnet-4-6",
            "--advisor",
            "claude-opus-4-8",
            "--session",
            session.to_str().unwrap(),
            "Review the design.",
        ],
        "",
    );
    assert!(!output.status.success());
    assert!(
        text(&output)
            .1
            .contains("is not supported with executor model")
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["messages"][1]["content"], json!([call]));
    let saved = noa_code_agent::Session::read(&session).unwrap();
    assert!(
        saved
            .messages
            .iter()
            .flat_map(|message| &message.blocks)
            .any(|block| {
                matches!(block, noa_code_core::Block::AdvisorCall { raw, model }
                    if raw == &call && model == "claude-opus-4-8")
            })
    );
}
