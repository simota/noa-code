use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn fullscreen_keeps_a_rejected_edit_in_transcript_across_turns() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let note = workspace.path("note.txt");
    let session = config.path("review.jsonl");
    let original = "preferred_label = prior_rejected_review_fixture;\n";
    std::fs::write(&note, original).unwrap();
    std::fs::create_dir(config.path("themes")).unwrap();
    std::fs::write(
        config.path("themes/review.json"),
        r##"{"overrides":{"diffRemovedDimmed":"#153453","diffAddedDimmed":"#325374"}}"##,
    )
    .unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "rejected-review",
            "write",
            json!({
                "path":"note.txt", "content":"preferred_label = requested_rejected_review_fixture;\n"
            }),
        )]),
        reply("Second fullscreen turn finished.", "end_turn"),
    ]);
    let mut command = diff_panel_command(&workspace, &config);
    command
        .env("ANTHROPIC_BASE_URL", &server.base)
        .env("NOA_TEST_TERMINAL_ROWS", "30")
        .env_remove("NO_COLOR");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--session",
            session.to_str().unwrap(),
            "--settings",
            r#"{"theme":"custom:review","permissions":{"ask":["Write(./note.txt)"]}}"#,
        ],
        &[
            ("Enter send", "Review a proposed file change.\r"),
            ("Enter decline", "no\r"),
            ("Turn interrupted. Submit a new prompt to continue.", ""),
            ("Enter send", "Continue the conversation.\r"),
            ("Second fullscreen turn finished.", ""),
            ("Enter send", "\x0f"),
            ("Conversation ·", "/"),
            ("Find / ", "prior_rejected_review_fixture\r"),
            ("prior_rejected_review_fixture · 1/1", "q"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let transcript = screen
        .split_once("Second fullscreen turn finished.")
        .and_then(|(_, after)| after.split_once("Conversation ·"))
        .expect("opened the transcript after the later turn")
        .1;
    assert!(
        transcript.contains("Edit rejected for note.txt"),
        "{transcript}"
    );
    assert!(
        transcript.contains("prior_rejected_review_fixture · 1/1"),
        "{transcript}"
    );
    assert!(
        transcript.contains("\x1b[48;2;21;52;83m-preferred_label = prior_rejected_review_fixture;"),
        "{transcript}"
    );
    assert!(
        transcript
            .contains("\x1b[48;2;50;83;116m+preferred_label = requested_rejected_review_fixture;"),
        "{transcript}"
    );
    assert_eq!(std::fs::read_to_string(note).unwrap(), original);
    assert!(
        !std::fs::read_to_string(session)
            .unwrap()
            .contains("prior_rejected_review_fixture")
    );
    assert!(
        !server.requests()[1]
            .to_string()
            .contains("prior_rejected_review_fixture")
    );
}

#[test]
fn theme_edit_review_highlights_words_and_dims_rejected_changes() {
    let workspace = Workspace::new();
    let state = Workspace::new();
    let note = workspace.path("note.txt");
    let session = state.path("review.jsonl");
    let original = "const café = alpha + guide + red;\n";
    std::fs::write(&note, original).unwrap();
    std::fs::create_dir(state.path("themes")).unwrap();
    std::fs::write(
        state.path("themes/review.json"),
        json!({"overrides":{
            "diffRemoved":"#110001","diffAdded":"#220002",
            "diffRemovedWord":"#330003","diffAddedWord":"#440004",
            "diffRemovedDimmed":"#550005","diffAddedDimmed":"#660006"
        }})
        .to_string(),
    )
    .unwrap();
    let server = FakeAnthropic::serving(vec![tool_batch([(
        "revise",
        "write",
        json!({"path":"note.txt", "content":
        "const café = beta + guide + blue;\n"}),
    )])]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CODE_NO_FLICKER", "0")
        .env("TERM", "xterm")
        .env_remove("NO_COLOR");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--session",
            session.to_str().unwrap(),
            "--settings",
            r#"{"theme":"custom:review","permissions":{"ask":["Write(./note.txt)"]}}"#,
        ],
        &[
            ("Enter send", "Revise the fixture.\r"),
            ("Enter decline", "no\r"),
            ("Turn interrupted. Submit a new prompt to continue.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert_eq!(output.status.code(), Some(1), "{screen}");
    let (proposal, after) = screen.split_once("Enter decline").unwrap();
    for (color, word) in [
        ("51;0;3", "alpha"),
        ("51;0;3", "red"),
        ("68;0;4", "beta"),
        ("68;0;4", "blue"),
    ] {
        assert!(
            proposal.contains(&format!("\x1b[48;2;{color}m{word}")),
            "{screen}"
        );
    }
    assert!(
        proposal.contains("\x1b[48;2;17;0;1m + guide + "),
        "{screen}"
    );
    assert!(
        proposal.contains("\x1b[48;2;34;0;2m + guide + "),
        "{screen}"
    );
    assert!(
        after.contains("\x1b[48;2;85;0;5m-const café = alpha + guide + red;"),
        "{screen}"
    );
    assert!(
        after.contains("\x1b[48;2;102;0;6m+const café = beta + guide + blue;"),
        "{screen}"
    );
    assert_eq!(std::fs::read_to_string(note).unwrap(), original);
    assert_eq!(server.requests().len(), 1);
    let saved = noa_code_agent::Session::read(&session).unwrap();
    assert_eq!(saved.stop, Some(noa_code_core::StopReason::Interrupted));
    assert!(saved.messages.iter().flat_map(|message| &message.blocks).any(|block| {
        matches!(block, noa_code_core::Block::ToolResult { call_id, is_error: true, .. } if call_id == "revise")
    }));
}

#[test]
fn theme_backgrounds_color_user_and_shell_entries_in_terminal_history() {
    for fullscreen in [false, true] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        std::fs::create_dir(state.path("themes")).unwrap();
        std::fs::write(
            state.path("themes/messages.json"),
            r##"{"overrides":{
            "userMessageBackground":"#123456","bashMessageBackgroundColor":"#654321"
        }}"##,
        )
        .unwrap();
        let server = FakeAnthropic::answering(&["Themed fixture reply."]);
        let mut command = diff_panel_command(&workspace, &state);
        command
            .env("ANTHROPIC_BASE_URL", &server.base)
            .env("CLAUDE_CODE_NO_FLICKER", if fullscreen { "1" } else { "0" })
            .env_remove("NO_COLOR");
        let output = terminal_sequence_with_stdout(
            command,
            &[
                "--trust-project-instructions",
                "--settings",
                r#"{"theme":"custom:messages","respondToBashCommands":false}"#,
            ],
            &[
                ("Enter send", "A themed request.\r"),
                ("Themed fixture reply.", ""),
                ("Enter send", "!printf 'shell-%s\\n' paint-fixture\r"),
                ("shell-paint-fixture", ""),
                ("Enter send", "\x0f"),
                ("Conversation ·", "q"),
                ("Enter send", "/exit\r"),
            ],
            true,
        );
        let screen = text(&output).1;
        assert!(output.status.success(), "{screen}");
        let (chat, transcript) = screen.split_once("Conversation ·").unwrap();
        for rendered in [chat, transcript] {
            assert!(
                rendered.contains("\x1b[48;2;18;52;86mA themed request."),
                "{rendered}"
            );
            assert!(
                rendered.contains("\x1b[48;2;101;67;33m! printf 'shell-%s\\n' paint-fixture"),
                "{rendered}"
            );
        }
        assert_eq!(server.requests().len(), 1);
    }
}
