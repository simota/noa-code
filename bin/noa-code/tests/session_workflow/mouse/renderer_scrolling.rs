use super::support::save_scroll_fixture;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::renderer_fixtures::transcript_row;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::terminal::without_sgr;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::Write;

#[test]
fn terminal_renderer_scrolls_the_conversation_without_moving_or_sending_the_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let path = state.path("scroll.jsonl");
    save_scroll_fixture(&path, &workspace);
    let before = std::fs::read(&path).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env("TERM", "xterm");
    let mut steps = VecDeque::from([
        ("Scrollable Response 12", "Draft stays here\x1b[1;5H"),
        ("Earlier prompt", "\x1b[1;5F"),
        ("Scrollable Response 12", "\x03/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            let following = &screen[end..];
            let ready = terminal_prompt(following, "Enter send")?;
            if steps.len() != 3 {
                assert!(terminal_prompt(following, "Draft stays here").is_some());
            }
            steps.pop_front();
            Some((end + ready, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn fullscreen_scroll_header_jumps_to_the_latest_hidden_prompt_and_keeps_the_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (command, path) = selection_reply(&state, &workspace, "Previous response.");
    let reply: String = (0..70)
        .map(|row| format!("Navigation archive row {row:02}\n"))
        .collect();
    let mut journal = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    for (role, text) in [
        (
            "user",
            "Inspect the latest transcript\nKeep the second line visible",
        ),
        ("assistant", reply.as_str()),
    ] {
        writeln!(
            journal,
            "{}",
            json!({"message":{"role":role,"blocks":[{"type":"text","text":text}]}})
        )
        .unwrap();
    }
    let before = std::fs::read(&path).unwrap();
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
            let (marker, keys) = match step {
                0 => ("Navigation archive row 69", "Keep my draft\x1b[5~"),
                1 => ("Jump to bottom", "\x1b[<0;2;1M\x1b[<0;2;1m\x0c"),
                2 => ("\x1b[2J", "\x1b[1;5F"),
                3 => ("Navigation archive row 69", "\x03/exit\r"),
                _ => return None,
            };
            let start = terminal_prompt(screen, marker)?;
            let end = start + terminal_prompt(&screen[start..], "Enter send")?;
            step += 1;
            Some((end, keys.into()))
        },
    );
    let screen = text(&result).1;
    assert!(result.status.success(), "{screen}");
    let frames: Vec<_> = screen
        .split("\x1b[?2026h")
        .filter(|frame| frame.contains("Enter send"))
        .collect();
    let header = "↑ Previous prompt · Inspect the latest transcript";
    let scrolled = frames
        .iter()
        .position(|frame| frame.contains(header))
        .expect("previous prompt header");
    assert!(!frames[scrolled - 1].contains(header), "{screen}");
    let target = frames[scrolled + 1];
    assert_eq!(
        transcript_row(target.as_bytes(), "Inspect the latest transcript"),
        Some(3),
        "{target}"
    );
    assert!(
        target.contains("Keep the second line visible")
            && without_sgr(target).contains("› Keep my draft"),
        "{target}"
    );
    assert!(!target.contains(header), "{target}");
    assert!(
        !frames
            .iter()
            .rfind(|frame| frame.contains("Navigation archive row 69"))
            .unwrap()
            .contains(header),
        "{screen}"
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn terminal_renderer_config_menu_can_turn_off_auto_scroll() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let path = state.path("follow.jsonl");
    save_scroll_fixture(&path, &workspace);
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env("TERM", "xterm");
    let select = format!("{}\r", "\x1b[B".repeat(10));
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        &[
            ("Enter send", "/config\r"),
            ("Auto-scroll                            On", &select),
            ("Enter send", "/config\r"),
            ("Auto-scroll                            Off", "\x1b"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(state.path("settings.json")).unwrap())
            .unwrap()["autoScrollEnabled"],
        false
    );
}

#[test]
fn terminal_renderer_switches_while_the_turn_is_running_without_sending_a_prompt() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env_remove("CLAUDE_CODE_NO_FLICKER")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS")
        .env("TERM", "xterm");
    let clicks: String = (20..=23)
        .map(|row| format!("\x1b[<0;7;{row}M\x1b[<0;7;{row}m"))
        .collect();
    let mut steps = VecDeque::from([
        ("Working · /btw", "/tui fullscreen\r".to_owned()),
        ("Terminal renderer: fullscreen", "ab界cd".into()),
        ("› ab界cd", format!("{clicks}X")),
        ("› ab界Xcd", String::new()),
        ("The worker completed its hook.", "\x03/exit\r".into()),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "Render the pending user task",
        ],
        true,
        move |screen| {
            let (marker, _) = steps.front()?;
            let end = terminal_prompt(screen, marker)?;
            let consumed = match *marker {
                "Terminal renderer: fullscreen" => {
                    assert!(
                        terminal_prompt(&screen[..end], "Render the pending user task").is_some()
                    );
                    end
                }
                "› ab界Xcd" => {
                    std::fs::write(&release, "").unwrap();
                    end
                }
                "The worker completed its hook." => {
                    end + terminal_prompt(&screen[end..], "Enter send")?
                }
                _ => end,
            };
            Some((consumed, steps.pop_front()?.1))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("Queued: /tui"), "{screen}");
    assert!(screen.contains("\x1b[?1049h"), "{screen}");
    assert!(screen.contains("\x1b[?1049l"), "{screen}");
}
