use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn child_sessions_are_resumable_by_id_and_hidden_from_discovery() {
    let workspace = Workspace::new();
    let first = "550e8400-e29b-41d4-a716-446655440061";
    let child = "550e8400-e29b-41d4-a716-446655440062";
    let forced = "550e8400-e29b-41d4-a716-446655440063";
    let server = FakeAnthropic::answering(&["Finished."; 5]);
    let launch = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("TERM", "xterm")
            .env_remove("CLAUDE_CODE_SKIP_PROMPT_HISTORY")
            .env_remove("CLAUDE_CODE_CHILD_SESSION")
            .env_remove("CLAUDE_CODE_FORCE_SESSION_PERSISTENCE");
        command
    };
    for (id, title, question, nested, force) in [
        (first, "Ordinary title", "Ordinary question.", false, false),
        (child, "Child title", "Child question.", true, false),
        (forced, "Forced title", "Forced question.", true, true),
    ] {
        let mut command = launch();
        command.env("CLAUDECODE", "1");
        if nested {
            command.env("CLAUDE_CODE_CHILD_SESSION", "1");
        }
        if force {
            command
                .env("CLAUDE_CODE_FORCE_SESSION_PERSISTENCE", "1")
                .env("NOA_CODE_CHILD_NO_SESSION_PERSISTENCE", "1");
        }
        let output = command
            .args([
                "--plain",
                "--no-compaction",
                "--session-id",
                id,
                "--name",
                title,
                question,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        if id == child {
            let output = launch()
                .args([
                    "--plain",
                    "--continue",
                    "Continue the most recent visible session.",
                ])
                .output()
                .unwrap();
            assert!(output.status.success(), "{:?}", text(&output));
        }
    }
    let output = launch()
        .args(["--plain", "--resume", child, "Continue the child by ID."])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    assert!(
        user_texts(&requests[2])
            .iter()
            .any(|text| text.ends_with("Ordinary question."))
    );
    assert!(
        !user_texts(&requests[2])
            .iter()
            .any(|text| text.ends_with("Child question."))
    );
    assert!(
        user_texts(&requests[4])
            .iter()
            .any(|text| text.ends_with("Child question."))
    );

    let picker = terminal_sequence(
        launch(),
        &["--plain", "--resume"],
        &[("Choose a session number", "\n")],
    );
    let (stdout, stderr) = text(&picker);
    assert!(picker.status.success(), "{stdout}\n{stderr}");
    let picker = format!("{stdout}\n{stderr}");
    assert!(picker.contains("Ordinary title"), "{picker}");
    assert!(picker.contains("Forced title"), "{picker}");
    assert!(!picker.contains("Child title"), "{picker}");
}

#[test]
fn skip_prompt_history_keeps_conversations_ephemeral() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["Finished."; 2]);
    let launch = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("TERM", "xterm")
            .env("CLAUDE_CODE_SKIP_PROMPT_HISTORY", "1")
            .env("CLAUDE_CODE_FORCE_SESSION_PERSISTENCE", "1");
        command
    };
    let explicit = workspace.path("explicit.jsonl");
    let output = launch()
        .args([
            "-p",
            "--session",
            explicit.to_str().unwrap(),
            "Do not archive this prompt.",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(!explicit.exists());

    let output = terminal_sequence(
        launch(),
        &["--plain"],
        &[
            ("noa-code> ", "Temporary discussion.\n"),
            ("noa-code> ", "/save manual.jsonl\n"),
            ("noa-code> ", "/clear\n"),
            ("noa-code> ", "/exit\n"),
        ],
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Started a new conversation."), "{stdout}");
    assert!(
        stderr.contains("Session persistence is disabled"),
        "{stderr}"
    );
    assert!(!workspace.path("manual.jsonl").exists());
    assert!(!workspace.path("noa-code/sessions").exists());
}

#[test]
fn bash_marks_child_sessions_and_propagates_disabled_persistence() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "child-env",
            "bash",
            json!({"command":r#"printf '%s:%s:%s' "$CLAUDECODE" "$CLAUDE_CODE_CHILD_SESSION" "$NOA_CODE_CHILD_NO_SESSION_PERSISTENCE""#}),
        )]),
        reply("Parent finished.", "end_turn"),
        reply("Child finished.", "end_turn"),
    ]);
    let launch = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env_remove("CLAUDE_CODE_SKIP_PROMPT_HISTORY")
            .env_remove("CLAUDE_CODE_CHILD_SESSION")
            .env_remove("CLAUDE_CODE_FORCE_SESSION_PERSISTENCE");
        command
    };
    let parent = launch()
        .args([
            "-p",
            "--no-session-persistence",
            "--permissions",
            "full",
            "Run the child environment fixture.",
        ])
        .output()
        .unwrap();
    assert!(parent.status.success(), "{:?}", text(&parent));
    let requests = server.requests();
    let result = &requests[1]["messages"].as_array().unwrap().last().unwrap()["content"][0];
    assert_eq!(result["tool_use_id"], "child-env");
    assert_eq!(result["content"].as_str().unwrap().trim(), "exit: 0\n1:1:1");

    let child = launch()
        .env("CLAUDE_CODE_CHILD_SESSION", "1")
        .env("NOA_CODE_CHILD_NO_SESSION_PERSISTENCE", "1")
        .args(["--plain", "Continue in an ephemeral child."])
        .output()
        .unwrap();
    assert!(child.status.success(), "{:?}", text(&child));
    assert!(!workspace.path("noa-code/sessions").exists());
}
