use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn send_user_message_is_delivered_as_a_tool_result_and_can_supply_the_final_answer() {
    let workspace = Workspace::new();
    let report = workspace.path("report.md");
    std::fs::write(&report, "report body").unwrap();
    let uploaded = json!({
        "file_uuid":"d8a25bcc-28b0-4c99-aab4-f438452c474a",
        "file_name":"drawing.png","size":9,"is_image":true
    });
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "user-message",
            "SendUserMessage",
            json!({"message":"The **report** is ready.","status":"proactive",
                "attachments":["report.md", uploaded]}),
        )]),
        reply("", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "--brief",
            "-p",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--verbose",
            "Send the report.",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let (stdout, stderr) = text(&output);
    assert!(!stderr.contains("The **report** is ready."), "{stderr}");
    let frames: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        frames[0]["tools"]
            .as_array()
            .unwrap()
            .contains(&json!("SendUserMessage"))
    );
    let delivered = frames
        .iter()
        .find(|frame| frame["tool_use_result"]["message"] == "The **report** is ready.")
        .unwrap();
    assert_eq!(delivered["type"], "user");
    assert_eq!(
        delivered["message"]["content"][0]["tool_use_id"],
        "user-message"
    );
    assert_eq!(delivered["tool_use_result"]["status"], "proactive");
    assert_eq!(
        delivered["tool_use_result"]["attachments"],
        json!([report, uploaded])
    );
    assert!(delivered["tool_use_result"]["sentAt"].is_number());
    assert_eq!(delivered["tool_use_result"]["rendered_locally"], true);
    assert!(
        frames.last().unwrap()["result"]
            .as_str()
            .unwrap()
            .starts_with("The **report** is ready.")
    );
    let requests = server.requests();
    assert!(
        requests[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "SendUserMessage"
                && tool["input_schema"]["required"] == json!(["message", "status"]),)
    );
    assert_eq!(
        requests[1]["messages"].as_array().unwrap().last().unwrap()["content"][0]["tool_use_id"],
        "user-message",
    );
}

#[test]
fn send_user_message_requires_opt_in_and_respects_tool_selection_and_permissions() {
    let workspace = Workspace::new();
    for (environment, flags, expected) in [
        ("0", &[][..], false),
        ("1", &[][..], true),
        ("0", &["--brief", "--tools", "SendUserMessage"][..], true),
        ("1", &["--tools", "Read"][..], false),
        ("1", &["--disallowedTools", "SendUserMessage"][..], false),
        ("1", &["--bare"][..], false),
        (
            "1",
            &[
                "--settings",
                r#"{"permissions":{"deny":["SendUserMessage"]}}"#,
            ][..],
            false,
        ),
    ] {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CODE_BRIEF", environment)
            .args([
                "-p",
                "--no-session-persistence",
                "--output-format",
                "stream-json",
                "--verbose",
            ])
            .args(flags)
            .args(["--", "/context"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{flags:?}: {:?}", text(&output));
        let init: Value = serde_json::from_str(text(&output).0.lines().next().unwrap()).unwrap();
        assert_eq!(
            init["tools"]
                .as_array()
                .unwrap()
                .contains(&json!("SendUserMessage")),
            expected,
            "{flags:?}",
        );
    }
}

#[test]
fn send_user_message_prints_only_validated_updates_during_text_output() {
    let workspace = Workspace::new();
    let outside = Workspace::new();
    std::fs::write(outside.path("private.txt"), "fixture file").unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            (
                "invalid-message",
                "SendUserMessage",
                json!({"message":"Rejected text","status":"unsupported"}),
            ),
            (
                "denied-attachment",
                "SendUserMessage",
                json!({
                    "message":"Unapproved attachment","status":"normal","attachments":[outside.path("private.txt")]
                }),
            ),
            (
                "visible-message",
                "SendUserMessage",
                json!({"message":"Fixture update","status":"proactive"}),
            ),
        ]),
        reply("Final reply", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "--brief",
            "-p",
            "--no-session-persistence",
            "Show me progress.",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let (stdout, stderr) = text(&output);
    assert_eq!(stdout.trim(), "Final reply");
    assert!(stderr.contains("Update: Fixture update"), "{stderr}");
    assert!(!stderr.contains("Rejected text"), "{stderr}");
    assert!(!stderr.contains("Unapproved attachment"), "{stderr}");
    let requests = server.requests();
    let results = requests[1]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_array()
        .unwrap();
    assert_eq!(results[0]["is_error"], true);
    assert_eq!(results[1]["is_error"], true);
    assert_eq!(results[2]["content"], "Fixture update");
}

#[test]
fn send_user_message_is_reserved_for_the_session_with_a_user() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "delegate",
            "Agent",
            json!({"description":"Review","prompt":"Check the note.","subagent_type":"reviewer"}),
        )]),
        reply("Reviewed.", "end_turn"),
        reply("Done.", "end_turn"),
    ]);
    let definitions = r#"{"reviewer":{"description":"Review a note","prompt":"Review the note."}}"#;
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "--brief",
            "-p",
            "--no-session-persistence",
            "--tools=Agent,Read,SendUserMessage",
            "--agents",
            definitions,
            "Delegate the review.",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let contains = |index: usize, name: &str| {
        requests[index]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == name)
    };
    assert!(contains(0, "SendUserMessage"));
    assert!(contains(1, "read"));
    assert!(!contains(1, "SendUserMessage"));
    assert!(contains(2, "SendUserMessage"));
}
