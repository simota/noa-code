use super::support::renderer_mouse_fixture;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::renderer_fixtures::save_focus_fixture;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::renderer_fixtures::transcript_row;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;

#[test]
fn clicking_unmodified_content_emits_only_the_requested_cursor_move() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (mut command, path) = selection_reply(&state, &workspace, "Click this text");
    command.env("NO_COLOR", "1");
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
                    let row = transcript_row(&screen[..end], "Click this text")?;
                    let end = end + terminal_prompt(&screen[end..], "\x1b[?2026l")?;
                    (
                        end,
                        format!(
                            "abcd\x1b[<0;4;{row}M\x1b[<0;4;{row}m\x1b[<0;32;12M\x1b[<0;32;12m\x1b[<0;4;20M\x1b[<0;4;20mX"
                        ),
                    )
                }
                1 => (terminal_prompt(screen, "› aXbcd")?, "\x03/exit\r".into()),
                _ => return None,
            };
            step += 1;
            Some((end, keys))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let (_, after) = screen.split_once("› abcd").unwrap();
    let (_, clicks) = after.split_once("\x1b[?2026l").unwrap();
    let (clicks, _) = clicks.split_once("\x1b[?2026h").unwrap();
    assert_eq!(clicks, "\x1b[20;4H");
}

#[test]
fn terminal_renderer_mouse_scrolls_and_places_the_caret() {
    renderer_mouse_fixture(false, false, "3", 30, "ab界Xcd");
}

#[test]
fn terminal_renderer_mouse_drag_copies_wide_text_and_preserves_the_draft() {
    renderer_drag_fixture(true);
}

#[test]
fn terminal_renderer_mouse_drag_allows_manual_copy_when_copy_on_select_is_off() {
    renderer_drag_fixture(false);
}

#[test]
fn terminal_renderer_mouse_double_click_selects_a_path_and_triple_click_selects_the_row() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let filename = "src/界.rs";
    let (command, path) = selection_reply(&state, &workspace, &format!("Open {filename} now"));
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
                    let row = transcript_row(&screen[..end], filename)?;
                    (end, format!("\x1b[<0;11;{row}M\x1b[<0;11;{row}m").repeat(3))
                }
                1 => (
                    terminal_prompt(screen, "\x1b]52;c;T3BlbiBzcmMv55WMLnJzIG5vdw==\x07")?,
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
    let clips: Vec<_> = screen
        .split("\x1b]52;c;")
        .skip(1)
        .filter_map(|clip| clip.split_once('\x07').map(|(value, _)| value))
        .collect();
    assert_eq!(
        clips,
        ["c3JjL+eVjC5ycw==", "T3BlbiBzcmMv55WMLnJzIG5vdw=="],
        "{screen}"
    );
}

fn renderer_drag_fixture(copy_on_select: bool) {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let path = state.path("mouse-selection.jsonl");
    save_focus_fixture(&path, &workspace);
    let mut journal = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(
        journal,
        "{}",
        json!({"message":{"role":"assistant","blocks":[
        {"type":"text","text":"Copy 界x this"}
    ]},"stop":"end_turn"})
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
            .env("CLAUDE_CODE_NO_FLICKER", "1")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS")
            .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
            .env("TERM", "xterm");
        command
    };
    if !copy_on_select {
        let configured = command()
            .args(["-p", "/config copyOnSelect=false"])
            .output()
            .unwrap();
        assert!(configured.status.success(), "{}", text(&configured).1);
        let global: Value =
            serde_json::from_slice(&std::fs::read(state.path(".claude.json")).unwrap()).unwrap();
        assert_eq!(global["copyOnSelect"], false);
    }
    let mut step = 0;
    let mut copy_row = None;
    let output = drive_terminal(
        command(),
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
                    copy_row = Some(transcript_row(&screen[..end], "Copy 界x this")?);
                    (end, "draft kept".into())
                }
                1 => {
                    let end = terminal_prompt(screen, "› draft kept")?;
                    let row = transcript_row(&screen[..end], "Copy 界x this").or(copy_row)?;
                    let drawn = end + terminal_prompt(&screen[end..], "\x1b[?2026l")?;
                    (
                        drawn,
                        format!("\x1b[<0;7;{row}M\x1b[<32;8;{row}M\x1b[<0;8;{row}m"),
                    )
                }
                2 if !copy_on_select => (
                    terminal_prompt(screen, "\x1b[7m界x\x1b[27m")?,
                    "\x1b[99;6u".into(),
                ),
                2 => (
                    terminal_prompt(screen, "\x1b]52;c;55WMeA==\x07")?,
                    "\x03".into(),
                ),
                3 => (
                    terminal_prompt(screen, "\x1b]52;c;55WMeA==\x07")?,
                    "\x7f".repeat("draft kept".len()) + "/exit\r",
                ),
                _ => return None,
            };
            step += 1;
            Some((end, keys))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(
        screen.matches("\x1b]52;c;55WMeA==\x07").count(),
        if copy_on_select { 2 } else { 1 },
        "{screen}"
    );
    assert!(screen.contains("\x1b[7m界x\x1b[27m"), "{screen}");
    assert!(
        screen.contains("\x1b[?1002h") && screen.contains("\x1b[?1002l"),
        "{screen}"
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
}
