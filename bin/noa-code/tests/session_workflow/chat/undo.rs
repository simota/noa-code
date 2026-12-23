use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use std::collections::VecDeque;

#[test]
fn chat_undo_restores_deleted_text_and_the_cursor_for_both_default_keys() {
    for undo in ["\x1f", "\x1b[45;6u", "\x1b[95;6u"] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        let undo = format!("{undo}Z");
        let output = terminal_sequence_with_stdout(
            command,
            &["--trust-project-instructions"],
            &[
                ("Enter send", "\x1b[200~left-tail\x1b[201~"),
                ("left-tail", "\x13\x13"),
                ("Draft restored", "\x1b[D\x1b[D\x1b[D\x1b[D\x7f"),
                ("lefttail", undo.as_str()),
                ("left-Ztail", "\x03\x1f!"),
                ("left-Z!tail", "\x03/exit\r"),
            ],
            true,
        );
        assert!(output.status.success(), "{}", text(&output).1);
    }
}

#[test]
fn chat_undo_uses_rebound_chords_while_working() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Chat","bindings":{
            "ctrl+_":null,"ctrl+x z":"chat:undo"
        }}]}"#,
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let mut steps = VecDeque::from([
        ("Working · /btw", "draft"),
        ("› draft", "\x13\x13"),
        ("Draft restored", "\x1b[200~ pasted\x1b[201~\x1fZ"),
        ("› draft pastedZ", "\x18z-undo"),
        ("› draft-undo", ""),
        ("The worker completed its hook.", ""),
        ("› draft-undo", "\x03/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            &hooks,
            "Hold for draft undo",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            if marker == "› draft-undo" {
                std::fs::write(&release, "").unwrap();
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("Queued: draft"), "{screen}");
}

#[test]
fn attached_chat_undo_restores_the_draft_without_sending_it() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "d7687c15-ceea-4da7-a60b-f1e90cf579a8";
    let hooks = hook_completing_during_edit(&workspace);
    std::fs::write(workspace.path("editor-opened"), "").unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    let started = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--model",
            "sonnet",
            "--settings",
            &hooks,
            "Verify attachment undo",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let output = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "draft"),
            ("noa-code> draft", "\x13\x13"),
            ("Draft restored", "\x1b[200~ discarded\x1b[201~"),
            ("noa-code> draft discarded", "\x1f-kept"),
            ("noa-code> draft-kept", "\x1a"),
        ],
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("Message queued."), "{screen}");
}
