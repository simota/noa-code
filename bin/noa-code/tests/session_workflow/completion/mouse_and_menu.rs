use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use std::collections::VecDeque;

#[test]
fn terminal_renderer_mouse_hovers_and_accepts_command_and_file_completions() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(workspace.path("notes-a.txt"), "First file").unwrap();
    std::fs::write(workspace.path("notes-界 draft.txt"), "Second file").unwrap();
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
            ("Enter send", "/sta"),
            ("Tab/Enter complete · ↑↓ choose", "\x1b[<35;29;23M"),
            ("\x1b[7m/stats ", "\x1b[<35;29;19M"),
            ("\x1b[7m/status ", "\x1b[<0;29;23M\x1b[<0;29;23m"),
            ("› /stats", "\x03check @not"),
            (
                "Tab: @notes-a.txt   @notes-界\\ draft.txt",
                "\x1b[<35;29;24M",
            ),
            (
                "\x1b[7m@notes-界\\ draft.txt \x1b[27m",
                "\x1b[<0;29;24M\x1b[<0;29;24m",
            ),
            ("› check @notes-界\\ draft.txt ", "\x03/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("\x1b[?1003h") && screen.contains("\x1b[?1003l"),
        "{screen}"
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn terminal_renderer_mouse_completions_respect_disabled_clicks() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (mut command, path) = selection_reply(&state, &workspace, "Previous answer");
    command.env("CLAUDE_CODE_DISABLE_MOUSE_CLICKS", "1");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        &[
            ("Enter send", "/sta"),
            (
                "Tab/Enter complete · ↑↓ choose",
                "\x1b[<35;29;23M\x1b[<0;29;23M\x1b[<0;29;23mX",
            ),
            ("› /staX", "\x03\x04\x04"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("\x1b[?1003h"), "{screen}");
}

#[test]
fn terminal_renderer_slash_menu_describes_selects_and_runs_commands() {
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
            ("Enter send", "/"),
            ("› /help     Show shortcuts and commands", ""),
            ("Tab/Enter complete · ↑↓ choose · Esc close", "\x1b[B\x1b[B"),
            ("\x1b[7m/status ", "\r"),
            ("› /status", ""),
            ("Enter run · ↑↓ choose · Esc close", "\r"),
            ("Session status", "\x1b"),
            ("Enter send", "/sta"),
            ("Tab/Enter complete", "\x1b"),
            ("Enter send", "\x7f"),
            ("\x1b[7m/status ", "\x03/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn terminal_renderer_mouse_accepts_a_command_suggestion_while_working() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS")
        .env("TERM", "xterm");
    let mut steps = VecDeque::from([
        ("Working · /btw", "/sta"),
        (
            "Tab: /status  /statusline  /stats",
            "\x1b[<0;29;24M\x1b[<0;29;24m",
        ),
        ("› /stats", ""),
        ("The worker completed its hook.", "\x03\x04\x04"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "Hold the current turn",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let mut end = terminal_prompt(screen, marker)?;
            if marker == "› /stats" {
                assert!(!finished.exists());
                std::fs::write(&release, "").unwrap();
            } else if marker == "The worker completed its hook." {
                end += terminal_prompt(&screen[end..], "Enter run · ↑↓ choose")?;
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("Queued: /stats"), "{screen}");
}

#[test]
fn working_chat_completes_file_mentions_with_the_keyboard_and_mouse() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    workspace.init_git();
    std::fs::write(workspace.path(".gitignore"), "notes-ignored.txt\n").unwrap();
    for name in [
        "notes-a.txt",
        "notes-界 draft.txt",
        "notes-denied.txt",
        "notes-ignored.txt",
    ] {
        std::fs::write(workspace.path(name), name).unwrap();
    }
    std::fs::write(
        state.path("settings.json"),
        r#"{"permissions":{"deny":["Read(./notes-denied.txt)"]}}"#,
    )
    .unwrap();
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS")
        .env("TERM", "xterm");
    let original_order = "Tab: @notes-a.txt   @notes-界\\ draft.txt";
    let complete_draft =
        "› Compare @notes-a.txt with @notes-界\\ draft.txt and @notes-界\\ draft.txt ";
    let mut steps = VecDeque::from([
        ("Working · /btw", "Compare @not"),
        (original_order, "\t"),
        ("› Compare @notes-a.txt ", "with @not"),
        (original_order, "\x1b[B"),
        ("Tab: @notes-界\\ draft.txt   @notes-a.txt", "\r"),
        (
            "› Compare @notes-a.txt with @notes-界\\ draft.txt ",
            "and @not",
        ),
        (original_order, "\x1b[<0;29;24M\x1b[<0;29;24m"),
        (complete_draft, ""),
        ("The worker completed its hook.", "\x03\x04\x04"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "Hold the current turn",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let mut end = terminal_prompt(screen, marker)?;
            if marker == complete_draft {
                assert!(!finished.exists());
                std::fs::write(&release, "").unwrap();
            } else if marker == "The worker completed its hook." {
                end += terminal_prompt(&screen[end..], "Enter send")?;
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("Queued: Compare"), "{screen}");
    assert!(!screen.contains("@notes-denied.txt"), "{screen}");
    assert!(!screen.contains("@notes-ignored.txt"), "{screen}");
}
