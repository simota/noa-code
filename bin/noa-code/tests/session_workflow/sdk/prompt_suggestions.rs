use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::replies::reply;
use crate::support::replies::reply_with_usage;
use crate::support::replies::tool_batch;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::process::Stdio;

#[test]
fn terminal_prompt_suggestions_insert_on_tab_and_right_and_leave_typed_text_in_control() {
    for (plain, fullscreen) in [(false, false), (false, true), (true, false)] {
        let workspace = Workspace::new();
        workspace.init_git();
        std::fs::write(workspace.path("notes.txt"), "Review notes.").unwrap();
        workspace.git(&["add", "notes.txt"]);
        workspace.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "Add review notes",
        ]);
        let warm = json!({"input_tokens":40,"cache_read_input_tokens":4096,"output_tokens":16});
        let server = FakeAnthropic::serving(vec![
            reply("The notes are ready.", "end_turn"),
            reply_with_usage("There is one check left.", "end_turn", warm.clone()),
            reply("Run the last check.", "end_turn"),
            reply_with_usage("The check passed.", "end_turn", warm.clone()),
            reply("Update the notes.", "end_turn"),
            reply("The review is complete.", "end_turn"),
        ]);
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env_remove("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION")
            .env("CLAUDE_CODE_NO_FLICKER", if fullscreen { "1" } else { "0" })
            .env("NOA_TEST_TERMINAL_COLUMNS", "110");
        if plain {
            command.arg("--plain");
        }
        let idle = if plain { "noa-code> " } else { "Enter send" };
        let mut steps = VecDeque::from([
            ("Review recent changes to @notes.txt", None, "\t\r"),
            (
                "The notes are ready.",
                Some(idle),
                "Identify the last check.\r",
            ),
            ("Run the last check.", None, "\x1b[C\r"),
            ("Update the notes.", None, "Leave the notes as they are.\r"),
            ("The review is complete.", Some(idle), "\x04\x04"),
        ]);
        let output = drive_terminal(
            command,
            &[
                "--trust-project-instructions",
                "--model",
                "sonnet",
                "--settings",
                r#"{"promptSuggestionEnabled":true}"#,
            ],
            true,
            move |screen| {
                let (marker, ready, keys) = steps.front().copied()?;
                let mut end = terminal_prompt(screen, marker)?;
                if let Some(ready) = ready {
                    end += terminal_prompt(&screen[end..], ready)?;
                }
                steps.pop_front();
                Some((end, keys.into()))
            },
        );
        assert!(
            output.status.success(),
            "{plain}/{fullscreen}: {}",
            text(&output).1
        );
        let requests = server.requests();
        assert_eq!(requests.len(), 6, "{plain}/{fullscreen}");
        for (index, prompt) in [
            (0, "Review recent changes to @notes.txt"),
            (1, "Identify the last check."),
            (3, "Run the last check."),
            (5, "Leave the notes as they are."),
        ] {
            let messages = requests[index]["messages"].as_array().unwrap();
            assert!(
                messages.last().unwrap()["content"]
                    .to_string()
                    .contains(prompt),
                "{plain}/{fullscreen} {index}: {messages:?}"
            );
        }
        assert!(
            !requests[5]["messages"]
                .to_string()
                .contains("Update the notes.")
        );
    }
}

#[test]
fn sdk_prompt_suggestions_follow_successful_results_without_entering_the_conversation() {
    let workspace = Workspace::new();
    let warm = json!({"input_tokens":12,"cache_read_input_tokens":4096,"output_tokens":24});
    let server = FakeAnthropic::serving(vec![
        reply_with_usage("The test exists.", "end_turn", warm.clone()),
        reply_with_usage("The failing assertion is identified.", "end_turn", warm),
        reply_with_usage(
            "Fix the failing assertion.",
            "end_turn",
            json!({"cache_read_input_tokens":4096,"output_tokens":6}),
        ),
        reply("The failure is resolved.", "end_turn"),
    ]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--prompt-suggestions",
            "--session",
            workspace.path("suggestions.jsonl").to_str().unwrap(),
            "--model",
            "sonnet",
        ],
    );
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440031",
        json!("Find the test for incomplete inventory entries."),
    ));
    assert_eq!(stream.until("result")["result"], "The test exists.");
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440032",
        json!("Identify the failing assertion before editing."),
    ));
    let result = stream.until("result");
    assert_eq!(result["result"], "The failing assertion is identified.");
    let suggestion = stream.until("prompt_suggestion");
    assert_eq!(suggestion["session_id"], result["session_id"]);
    assert!(suggestion["uuid"].is_string());
    assert_eq!(suggestion["suggestion"], "Fix the failing assertion.");
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440033",
        json!("Explain the failure without editing."),
    ));
    assert_eq!(stream.until("result")["result"], "The failure is resolved.");
    stream.finish();

    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    let side = &requests[2];
    assert_eq!(side["model"], requests[1]["model"]);
    assert_eq!(side["system"], requests[1]["system"]);
    assert_eq!(side["tools"], requests[1]["tools"]);
    assert!(side["max_tokens"].as_u64().unwrap() < requests[1]["max_tokens"].as_u64().unwrap());
    let previous = requests[1]["messages"].as_array().unwrap();
    let predicted = side["messages"].as_array().unwrap();
    assert!(predicted.starts_with(previous));
    assert_eq!(
        predicted[previous.len()]["content"][0]["text"],
        "The failing assertion is identified."
    );
    assert_eq!(predicted[previous.len() + 1]["role"], "user");
    assert!(
        !requests[3]["messages"]
            .to_string()
            .contains("Fix the failing assertion.")
    );
    let saved = noa_code_agent::Session::read(&workspace.path("suggestions.jsonl")).unwrap();
    assert_eq!(saved.context.recorded_usage.len(), 4);
    assert!(
        saved
            .messages
            .iter()
            .flat_map(|message| &message.blocks)
            .all(|block| !matches!(block, noa_code_core::Block::Text(text) if text == "Fix the failing assertion."))
    );
}

#[test]
fn prompt_suggestions_require_print_stream_json_only_when_enabled() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![reply("Output only.", "end_turn")]);
    let invoke = |args: &[&str]| {
        noa_code_command(Some(&server), None)
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let invalid = invoke(&["-p", "--prompt-suggestions=on", "Write a report."]);
    assert!(!invalid.status.success());
    assert!(
        text(&invalid)
            .1
            .contains("--prompt-suggestions requires --print and --output-format=stream-json")
    );
    let invalid = invoke(&["-p", "--prompt-suggestions=maybe", "Write a report."]);
    assert!(!invalid.status.success());
    assert!(text(&invalid).1.contains("invalid value 'maybe'"));
    let disabled = invoke(&["-p", "--prompt-suggestions", "off", "Write a report."]);
    assert!(disabled.status.success(), "{}", text(&disabled).1);
    assert_eq!(text(&disabled).0.trim(), "Output only.");
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn print_prompt_suggestions_follow_tool_rounds_only_when_allowed() {
    for (plan, preference, utilization, predicted) in [
        (false, None, 0.5, true),
        (true, None, 0.5, false),
        (false, Some("false"), 0.5, false),
        (false, None, 0.97, false),
        (false, Some("true"), 0.97, true),
        (false, Some("true"), 1.0, false),
    ] {
        let workspace = Workspace::new();
        std::fs::write(workspace.path("notes.txt"), "Review notes.").unwrap();
        let reply_with_limits = reply_with_usage(
            "The notes identify the outstanding checks.",
            "end_turn",
            json!({"input_tokens":100,"cache_creation_input_tokens":4096,"output_tokens":24}),
        )
        .replace(
            "connection: close",
            &format!(
                "anthropic-ratelimit-unified-5h-utilization: {utilization}\r\nanthropic-ratelimit-unified-5h-reset: 4102444800\r\nconnection: close"
            ),
        );
        let fake = FakeAnthropic::serving(vec![
            tool_batch([("notes", "read", json!({"path":"notes.txt"}))]),
            reply_with_limits,
            reply("Run the outstanding checks.", "end_turn"),
        ]);
        let mut command = noa_code_command(Some(&fake), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env_remove("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION")
            .args([
                "-p",
                "--output-format=stream-json",
                "--verbose",
                "--prompt-suggestions=1",
                "--tools=Read",
            ]);
        if plan {
            command.arg("--permission-mode=plan");
        }
        if let Some(preference) = preference {
            command.env("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", preference);
        }
        let output = command
            .arg("Review the notes.")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        let events: Vec<Value> = text(&output)
            .0
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let completed = events
            .iter()
            .position(|event| event["type"] == "result")
            .unwrap();
        let suggest = events
            .iter()
            .position(|event| event["type"] == "prompt_suggestion");
        if predicted {
            assert_eq!(suggest, Some(completed + 1));
            assert_eq!(
                events[completed + 1]["suggestion"],
                "Run the outstanding checks."
            );
            assert_eq!(fake.requests().len(), 3);
        } else {
            assert!(suggest.is_none());
            assert_eq!(fake.requests().len(), 2);
        }
    }
}
