use super::support::fullscreen_permission;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn fullscreen_permission_allow_comment_follows_the_result() {
    let (workspace, result) = fullscreen_permission(
        false,
        &[
            ("[Allow] [Deny]", "\t"),
            ("── Allow comment", "Keep the fixture temporary.\x1b[Z"),
            ("Tab comment", "\t"),
            ("Keep the fixture temporary.", "\r"),
        ],
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("note.txt")).unwrap(),
        "Approved fixture"
    );
    assert_eq!(result["is_error"], false);
    let [output, comment] = result["content"].as_array().unwrap().as_slice() else {
        panic!("expected the tool output followed by the comment: {result}");
    };
    assert!(output["text"].as_str().unwrap().contains("note.txt"));
    assert_eq!(
        comment,
        &json!({"type":"text","text":"User comment on approval: Keep the fixture temporary."})
    );
}

#[test]
fn fullscreen_permission_deny_comment_reaches_the_model_without_writing() {
    let (workspace, result) = fullscreen_permission(
        false,
        &[
            ("[Allow] [Deny]", "\t"),
            ("── Allow comment", "Draft for the other choice.\t\x1b[C\t"),
            ("── Deny comment", "Summarize the change in chat.\r"),
        ],
    );
    assert!(!workspace.path("note.txt").exists());
    assert_eq!(result["is_error"], true);
    let content = result["content"].as_str().unwrap();
    assert!(content.contains("User denied this action: Summarize the change in chat."));
    assert!(!content.contains("Draft for the other choice."));
}

#[test]
fn fullscreen_permission_empty_deny_comment_stops_the_batch_and_keeps_results_for_the_next_turn() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            (
                "first-write",
                "write",
                json!({"path":"first.txt","content":"Denied"}),
            ),
            (
                "later-write",
                "write",
                json!({"path":"later.txt","content":"Skipped"}),
            ),
        ]),
        reply("New turn answered.", "end_turn"),
    ]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("TERM", "xterm")
        .env("NO_COLOR", "1")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env("NOA_TEST_TERMINAL_COLUMNS", "100");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            r#"{"permissions":{"ask":["Write(./first.txt)"],"allow":["Edit(./later.txt)"]}}"#,
        ],
        &[
            ("Enter send", "Write the two fixture files.\r"),
            ("nothing chosen", "\x1b[C\t"),
            ("── Deny comment", "\r"),
            ("Turn interrupted. Submit a new prompt to continue.", ""),
            ("Enter send", "Start an independent turn.\r"),
            ("New turn answered.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(!workspace.path("first.txt").exists());
    assert!(!workspace.path("later.txt").exists());
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let messages = requests[1]["messages"].as_array().unwrap();
    assert!(
        messages.last().unwrap()["content"]
            .to_string()
            .contains("Start an independent turn.")
    );
    let results = messages
        .iter()
        .flat_map(|message| message["content"].as_array().unwrap())
        .filter(|block| block["type"] == "tool_result")
        .collect::<Vec<_>>();
    let [denied, skipped] = results.as_slice() else {
        panic!("expected a result for each call: {results:?}");
    };
    assert_eq!(denied["tool_use_id"], "first-write");
    assert_eq!(denied["is_error"], true);
    assert_eq!(denied["content"], "The user denied permission.");
    assert_eq!(skipped["tool_use_id"], "later-write");
    assert_eq!(skipped["is_error"], true);
    assert!(
        skipped["content"]
            .as_str()
            .unwrap()
            .contains("skipped because the user interrupted")
    );
}
