use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::renderer_fixtures::save_focus_fixture;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;

#[test]
fn terminal_renderer_switches_preserves_history_and_restores_the_setting() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let path = state.path("renderer.jsonl");
    save_focus_fixture(&path, &workspace);
    std::fs::write(
        state.path(".claude.json"),
        json!({"projects":{workspace.0.to_str().unwrap(): {"hasTrustDialogAccepted":true}}})
            .to_string(),
    )
    .unwrap();
    let before = std::fs::read(&path).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
            .env_remove("CLAUDE_CODE_NO_FLICKER")
            .env("TERM", "xterm");
        command
    };
    let args = [
        "--trust-project-instructions",
        "--resume",
        path.to_str().unwrap(),
    ];
    let run = |command, steps: &[(&'static str, &'static str)]| {
        let mut steps = VecDeque::from(steps.to_vec());
        drive_terminal(command, &args, true, move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            let end = if marker == "Enter send" {
                end
            } else {
                end + terminal_prompt(&screen[end..], "Enter send")?
            };
            steps.pop_front();
            Some((end, keys.into()))
        })
    };
    let output = run(
        command(),
        &[
            ("Enter send", "/tui\r"),
            ("Terminal renderer: classic", "/tui fullscreen\r"),
            ("Latest final answer", "/exit\r"),
        ],
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let (_, fullscreen) = screen.split_once("\x1b[?1049h").unwrap();
    assert!(fullscreen.contains("Latest final answer"), "{fullscreen}");
    assert!(
        fullscreen.contains("Terminal renderer: fullscreen"),
        "{fullscreen}"
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(state.path("settings.json")).unwrap())
            .unwrap()["tui"],
        "fullscreen"
    );

    let mut disabled = command();
    disabled.env("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN", "1");
    disabled.env("CLAUDE_CODE_NO_FLICKER", "1");
    let output = run(
        disabled,
        &[
            ("Enter send", "/tui fullscreen\r"),
            ("Alternate screen is disabled", "/exit\r"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(!text(&output).1.contains("\x1b[?1049h"));

    let output = run(
        command(),
        &[
            ("Latest final answer", "/tui default\r"),
            ("Terminal renderer: classic", "/exit\r"),
        ],
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("\x1b[?1049l"), "{screen}");
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(state.path("settings.json")).unwrap())
            .unwrap()["tui"],
        "default"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn terminal_renderer_control_d_deletes_text_and_expires_the_exit_confirmation() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let before = std::fs::read(&path).unwrap();
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        &[
            ("Enter send", "界XY"),
            ("› 界XY\r\n", "\x1b[D\x04"),
            ("› 界X\r\n", "\x03\x04"),
            ("Press Ctrl+D again to exit", ""),
            ("Enter send", "\x04"),
            ("Press Ctrl+D again to exit", "keep"),
            ("› keep\r\n", "\x03\x04"),
            ("Press Ctrl+D again to exit", "\x04"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.matches("Press Ctrl+D again to exit").count() >= 3,
        "{screen}"
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn screen_reader_control_d_confirms_exit_without_submitting_the_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (mut command, path) = selection_reply(&state, &workspace, "Previous answer");
    command
        .env("CLAUDE_AX_SCREEN_READER", "1")
        .env("CLAUDE_AX_STARTUP_QUIET_MS", "0");
    let before = std::fs::read(&path).unwrap();
    let messages = noa_code_agent::Session::read(&path).unwrap().messages;
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        &[
            ("you: ", "keep\x04X"),
            ("keepX", "\x03\x04"),
            ("Press Ctrl+D again to exit", "\x04"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("keepX"), "{screen}");
    assert!(screen.contains("Press Ctrl+D again to exit"), "{screen}");
    assert!(std::fs::read(&path).unwrap().starts_with(&before));
    assert_eq!(
        noa_code_agent::Session::read(&path).unwrap().messages,
        messages
    );
}

#[test]
fn working_chat_control_d_confirms_exit_and_cancels_the_active_turn() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let hooks = hook_completing_during_edit(&workspace);
    let finished = workspace.path("hook-finished");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "--resume",
            path.to_str().unwrap(),
            "Hold this turn until exit",
        ],
        &[
            ("Working · /btw", "\x04"),
            ("Press Ctrl+D again to exit", "\x04"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!finished.exists(), "{screen}");
}

#[test]
fn editing_a_draft_keeps_the_conversation_and_input_area_on_screen() {
    for fullscreen in ["0", "1"] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let (mut command, path) = selection_reply(&state, &workspace, "Stable reply");
        command
            .env("CLAUDE_CODE_NO_FLICKER", fullscreen)
            .env("NO_COLOR", "1");
        let output = terminal_sequence_with_stdout(
            command,
            &[
                "--trust-project-instructions",
                "--resume",
                path.to_str().unwrap(),
            ],
            &[
                ("Enter send", "界ab"),
                ("› 界ab", "\x7f"),
                ("› 界a\x1b[K", "\x03/exit\r"),
            ],
            true,
        );
        let screen = text(&output).1;
        assert!(output.status.success(), "{screen}");
        let (_, edits) = screen.split_once("Enter send").unwrap();
        let (edits, _) = edits.rsplit_once("› 界a\x1b[K").unwrap();
        for unwanted in ["\x1b[2J", "\x1b[J", "\x1bD", "Stable reply"] {
            assert!(!edits.contains(unwanted), "{edits}");
        }
    }
}

#[test]
fn classic_renderer_redraw_restores_visible_conversation_and_draft_cursor() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (mut command, path) = selection_reply(&state, &workspace, "Recover this reply");
    command.env_remove("CLAUDE_CODE_NO_FLICKER");
    let before = std::fs::read(&path).unwrap();
    let mut step = 0;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        true,
        move |screen| {
            let (end, keys) = match step {
                0 => (terminal_prompt(screen, "Enter send")?, "left界XY"),
                1 => (terminal_prompt(screen, "› left界XY")?, "\x1b[D\x0c"),
                2 => {
                    let end = terminal_prompt(screen, "\x1b[2J")?;
                    let end = end + terminal_prompt(&screen[end..], "Recover this reply")?;
                    (end + terminal_prompt(&screen[end..], "› left界XY")?, "Z")
                }
                3 => (terminal_prompt(screen, "› left界XZY")?, "\x03/exit\r"),
                _ => return None,
            };
            step += 1;
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn terminal_renderer_redraw_bindings_preserve_the_selected_completion() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let before = std::fs::read(&path).unwrap();
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[
            {"context":"Chat","bindings":{"f8":"chat:clearScreen"}},
            {"context":"Global","bindings":{"ctrl+x g":"app:redraw"}}
        ]}"#,
    )
    .unwrap();
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        &[
            ("Enter send", "Review /sta"),
            ("Tab: /status  /statusline  /stats", "\x1b[B\x1b[B"),
            ("Tab: \x1b[7m/statusline\x1b[27m", "\x0c"),
            ("Tab: \x1b[7m/statusline\x1b[27m", "\x1b[107;9u"),
            ("Tab: \x1b[7m/statusline\x1b[27m", "\x1b[19~"),
            ("Tab: \x1b[7m/statusline\x1b[27m", "\r"),
            ("› Review /statusline", "\x0f"),
            ("Ctrl+O back", "\x18g"),
            ("Waiting for the next key", ""),
            ("Ctrl+O back", "q"),
            ("› Review /statusline", "\x03/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn working_chat_redraw_restores_classic_output_without_interrupting_the_turn() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (mut command, path) = selection_reply(&state, &workspace, "Restore this response");
    command.env_remove("CLAUDE_CODE_NO_FLICKER");
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    let mut step = 0;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "--resume",
            path.to_str().unwrap(),
            "Keep the hook running",
        ],
        true,
        move |screen| {
            let (end, keys) = match step {
                0 => (terminal_prompt(screen, "Working · /btw")?, "draft界XY"),
                1 => (terminal_prompt(screen, "› draft界XY")?, "\x1b[D\x0c"),
                2 => {
                    let end = terminal_prompt(screen, "\x1b[2J")?;
                    let end = end + terminal_prompt(&screen[end..], "Restore this response")?;
                    (end + terminal_prompt(&screen[end..], "› draft界XY")?, "Z")
                }
                3 => {
                    let end = terminal_prompt(screen, "› draft界XZY")?;
                    assert!(!finished.exists());
                    std::fs::write(&release, "").unwrap();
                    (end, "")
                }
                4 => {
                    let end = terminal_prompt(screen, "The worker completed its hook.")?;
                    (
                        end + terminal_prompt(&screen[end..], "Enter send")?,
                        "\x03/exit\r",
                    )
                }
                _ => return None,
            };
            step += 1;
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("Queued: draft"), "{screen}");
}
