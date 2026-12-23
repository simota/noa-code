use crate::support::cli::text;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::renderer_fixtures::transcript_row;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::terminal::without_sgr;
use crate::support::workspace::Workspace;

#[test]
fn terminal_renderer_scroll_context_honors_rebound_keys_and_chords() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let history = (0..60)
        .map(|line| format!("Archive line {line:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (command, path) = selection_reply(&state, &workspace, &history);
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Scroll","bindings":{
            "f8":"scroll:top","ctrl+x g":"scroll:bottom","pageup":null,"wheelup":null
        }}]}"#,
    )
    .unwrap();
    let result = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        &[
            ("Enter send", "draft\x1b[5~\x1b[<64;8;5M\x1b[19~"),
            ("Earlier prompt", "\x18g"),
            ("Archive line 59", "\x0f"),
            ("Ctrl+O back", "\x1b[19~"),
            ("Earlier prompt", "\x18g"),
            ("Archive line 59", "q"),
            ("Enter send", "\x03\x04\x04"),
        ],
        true,
    );
    let screen = text(&result).1;
    assert!(result.status.success(), "{screen}");
    let (prompt, _) = screen.split_once("Conversation · ").unwrap();
    assert!(!prompt.contains("Archive line 40"), "{prompt}");
    let visible = without_sgr(&screen);
    assert!(visible.contains("› draft"), "{screen}");
    assert!(!visible.contains("› draftg"), "{screen}");
}

#[test]
fn terminal_renderer_rebound_clear_discards_selection_without_editing_the_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let line = "Copy 界x this";
    let (command, path) = selection_reply(&state, &workspace, line);
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Scroll","bindings":{"esc":"selection:clear"}}]}"#,
    )
    .unwrap();
    let mut step = 0;
    let result = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        true,
        move |screen| {
            let (end, keys) = match step {
                0 => {
                    let end = terminal_prompt(screen, "Enter send")?;
                    let row = transcript_row(&screen[..end], line)?;
                    (
                        end,
                        format!("\x1b[<0;7;{row}M\x1b[<32;8;{row}M\x1b[<0;8;{row}m"),
                    )
                }
                1 => (
                    terminal_prompt(screen, "\x1b]52;c;55WMeA==\x07")?,
                    "\x1b".into(),
                ),
                2 => {
                    let end = terminal_prompt(screen, "\x1b[?2026h")?;
                    let end = end + terminal_prompt(&screen[end..], line)?;
                    let end = end + terminal_prompt(&screen[end..], "\x1b[?2026l")?;
                    (end, "\x03\x03".into())
                }
                _ => return None,
            };
            step += 1;
            Some((end, keys))
        },
    );
    let screen = text(&result).1;
    assert!(result.status.success(), "{screen}");
    assert_eq!(
        screen.matches("\x1b]52;c;55WMeA==\x07").count(),
        1,
        "{screen}"
    );
}

#[test]
fn terminal_renderer_mouse_selection_can_shrink_and_cross_the_anchor_with_shift() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let line = "Copy 界x this";
    let (command, path) = selection_reply(&state, &workspace, line);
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
                0 => {
                    let end = terminal_prompt(screen, "Enter send")?;
                    let row = transcript_row(&screen[..end], line)?;
                    (
                        end,
                        format!("\x1b[<0;7;{row}M\x1b[<32;8;{row}M\x1b[<0;8;{row}m"),
                    )
                }
                1 => (
                    terminal_prompt(screen, "\x1b]52;c;55WMeA==\x07")?,
                    "\x1b[1;2D\x03".into(),
                ),
                2 => (
                    terminal_prompt(screen, "\x1b]52;c;55WM\x07")?,
                    "\x1b[1;2F\x03".into(),
                ),
                3 => (
                    terminal_prompt(screen, "\x1b]52;c;55WMeCB0aGlz\x07")?,
                    "\x1b[1;2H\x03".into(),
                ),
                4 => (
                    terminal_prompt(screen, "\x1b]52;c;Q29weSA=\x07")?,
                    "/exit\r".into(),
                ),
                _ => return None,
            };
            step += 1;
            Some((end, keys))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("\x1b[7m界\x1b[27m"), "{screen}");
    assert!(screen.contains("\x1b[7mCopy \x1b[27m"), "{screen}");
}

#[test]
fn terminal_renderer_mouse_selection_scrolls_at_the_edge_and_copies_offscreen_text() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let history = (0..50)
        .map(|number| format!("History {number:02}!"))
        .collect::<Vec<_>>()
        .join("\n");
    let (command, path) = selection_reply(&state, &workspace, &history);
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
                0 => {
                    let end = terminal_prompt(screen, "Enter send")?;
                    terminal_prompt(&screen[..end], "\x1b[2;1HHistory ")?;
                    (end, "\x1b[<0;1;2M\x1b[<32;10;2M\x1b[<0;10;2m".into())
                }
                1 => {
                    let end = terminal_prompt(screen, "\x1b]52;c;")?;
                    (
                        end + terminal_prompt(&screen[end..], "\x07")?,
                        "\x1b[1;2A".into(),
                    )
                }
                2 => (
                    terminal_prompt(screen, "Jump to bottom")?,
                    "\x1b[1;5F".into(),
                ),
                3 => (terminal_prompt(screen, "Enter send")?, "\x03".into()),
                4 => (
                    terminal_prompt(screen, "\x1b]52;c;IQo=\x07")?,
                    "/exit\r".into(),
                ),
                _ => return None,
            };
            step += 1;
            Some((end, keys))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(screen.matches("\x1b]52;c;IQo=\x07").count(), 1, "{screen}");
}

#[test]
fn terminal_renderer_mouse_transcript_selection_survives_jumping_to_the_end() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let history = (0..50)
        .map(|number| format!("History {number:02}!"))
        .collect::<Vec<_>>()
        .join("\n");
    let (command, path) = selection_reply(&state, &workspace, &history);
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
                0 => (terminal_prompt(screen, "Enter send")?, "\x0f".into()),
                1 => (
                    terminal_prompt(screen, "Ctrl+O back")?,
                    "\x1b[<0;1;2M\x1b[<32;10;2M\x1b[<0;10;2m".into(),
                ),
                2 => {
                    let end = terminal_prompt(screen, "\x1b]52;c;")?;
                    (
                        end + terminal_prompt(&screen[end..], "\x07")?,
                        "\x1b[1;2A".into(),
                    )
                }
                3 => (
                    terminal_prompt(screen, "\x1b[7m!\x1b[27m")?,
                    "\x1b[F\x03".into(),
                ),
                4 => (terminal_prompt(screen, "\x1b]52;c;IQo=\x07")?, "q".into()),
                5 => (terminal_prompt(screen, "Enter send")?, "/exit\r".into()),
                _ => return None,
            };
            step += 1;
            Some((end, keys))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(screen.matches("\x1b]52;c;IQo=\x07").count(), 1, "{screen}");
}
