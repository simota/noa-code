use super::support::save_scroll_fixture;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::renderer_fixtures::transcript_row;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::without_sgr;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::time::{Duration, Instant};

#[test]
fn attached_terminal_mouse_scrolls_the_saved_output_and_places_the_caret() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "f721f417-af67-4882-b16c-08aba065fca8";
    let path = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    save_scroll_fixture(&path, &workspace);
    let before = std::fs::read(&path).unwrap();
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&job)
        .unwrap();
    std::fs::write(
        job.join("job.json"),
        json!({"id":&id[..8], "sessionId":id, "kind":"background", "cwd":workspace.0}).to_string(),
    )
    .unwrap();
    std::fs::write(
        state.path(".claude.json"),
        json!({"projects":{workspace.0.to_str().unwrap():{"hasTrustDialogAccepted":true}}})
            .to_string(),
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS")
        .env_remove("CLAUDE_CODE_SCROLL_SPEED")
        .env_remove("TERM_PROGRAM")
        .env_remove("TERMINAL_EMULATOR")
        .env("TERM", "xterm");
    let up = "\x1b[<64;8;5M".repeat(30);
    let down = "\x1b[<65;8;5M".repeat(30);
    let mut step = 0;
    let output = drive_terminal(command, &["attach", id], false, move |screen| {
        let (end, keys) = match step {
            0 => (
                terminal_prompt(screen, "noa-code> ")?,
                "/scroll-speed\r".to_owned(),
            ),
            1 => (
                terminal_prompt(screen, "Scroll speed · Auto (3 lines per notch)")?,
                "\x1b[C".to_owned(),
            ),
            2 => (
                terminal_prompt(screen, "Scroll speed · 4 lines per notch")?,
                "\r".to_owned(),
            ),
            3 => (terminal_prompt(screen, "noa-code> ")?, "abcde".to_owned()),
            4 => (terminal_prompt(screen, "noa-code> abcde")?, up.clone()),
            5 => (terminal_prompt(screen, "Earlier prompt")?, down.clone()),
            6 => (
                terminal_prompt(screen, "Scrollable Response 12")?,
                "\x1b[<0;6;6M\x1b[<0;6;6m\x1b[<0;13;22M\x1b[<0;13;22mX".to_owned(),
            ),
            7 => {
                let end = terminal_prompt(screen, "noa-code> abXcde")?;
                let row = transcript_row(&screen[..end], "Scrollable Response 12")?;
                (
                    end,
                    format!("\x1b[<0;1;{row}M\x1b[<32;10;{row}M\x1b[<0;10;{row}m"),
                )
            }
            8 => (
                terminal_prompt(screen, "\x1b]52;c;U2Nyb2xsYWJsZQ==\x07")?,
                "\x1a".to_owned(),
            ),
            _ => return None,
        };
        step += 1;
        Some((end, keys))
    });
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("\x1b[?2026l\x1b[22;13H\x1b[?2026h"),
        "{screen}"
    );
    assert!(screen.contains("\x1b[?1006h"), "{screen}");
    assert!(screen.contains("\x1b[?1006l"), "{screen}");
    let saved: Value =
        serde_json::from_slice(&std::fs::read(state.path("settings.json")).unwrap()).unwrap();
    assert_eq!(saved["env"]["CLAUDE_CODE_SCROLL_SPEED"], "4");
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn attached_terminal_scroll_header_jumps_to_the_saved_prompt() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "5dab93a9-def6-4214-b3f9-d5c694a315a5";
    let path = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    save_scroll_fixture(&path, &workspace);
    let reply: String = (0..60)
        .map(|row| format!("Saved navigation row {row:02}\n"))
        .collect();
    let mut journal = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    for (role, content) in [
        (
            "user",
            "Review the saved prompt\nFull saved question detail",
        ),
        ("assistant", reply.as_str()),
    ] {
        writeln!(
            journal,
            "{}",
            json!({"message":{"role":role,"blocks":[{"type":"text","text":content}]}})
        )
        .unwrap();
    }
    let before = std::fs::read(&path).unwrap();
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&job)
        .unwrap();
    std::fs::write(
        job.join("job.json"),
        json!({
            "id":&id[..8], "sessionId":id, "kind":"background", "cwd":workspace.0,
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        state.path(".claude.json"),
        json!({
            "projects":{workspace.0.to_str().unwrap():{"hasTrustDialogAccepted":true}},
        })
        .to_string(),
    )
    .unwrap();
    let mut command = diff_panel_command(&workspace, &state);
    command
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
    let mut step = 0;
    let output = drive_terminal(command, &["attach", id], false, move |screen| {
        let (marker, keys) = match step {
            0 => ("Saved navigation row 59", "Draft before click\x1b[5~"),
            1 => ("Jump to bottom", "\x1b[<0;2;2M\x1b[<0;2;2m\x0c"),
            2 => ("noa-code> Draft before click", "\x1a"),
            _ => return None,
        };
        let start = terminal_prompt(screen, marker)?;
        let end = start + terminal_prompt(&screen[start..], "\x1b[?2026l")?;
        step += 1;
        Some((end, keys.into()))
    });
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let frames: Vec<_> = screen
        .split("\x1b[2J")
        .filter(|frame| frame.contains("noa-code> "))
        .collect();
    let marker = "↑ Previous prompt · Review the saved prompt";
    let scrolled = frames
        .iter()
        .position(|frame| frame.contains(marker))
        .expect("attached previous prompt header");
    assert_eq!(transcript_row(frames[scrolled].as_bytes(), marker), Some(2));
    let clicked = frames[scrolled + 1];
    assert!(
        clicked.contains("Full saved question detail")
            && clicked.contains("noa-code> Draft before click"),
        "{clicked}"
    );
    assert!(!clicked.contains(marker), "{clicked}");
    assert_eq!(
        transcript_row(clicked.as_bytes(), "Review the saved prompt"),
        Some(3)
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn attached_terminal_auto_follow_holds_through_streaming_and_can_jump_to_latest() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "48cfb0c8-1968-470c-ac77-7c046c746b65";
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS")
            .env("TERM", "xterm");
        command
    };
    let started = command()
        .args([
            "--bg",
            "--session-id",
            id,
            "--trust-project-instructions",
            "/color green",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run = std::fs::read_to_string(job.join("current")).unwrap();
    let output_path = job.join(format!("run-{run}/output"));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = std::fs::read(&output_path).unwrap();
        let color_set = output.split_inclusive(|&byte| byte == b'\n').any(|line| {
            line.ends_with(b"\n")
                && serde_json::from_slice::<Value>(line).is_ok_and(|frame| {
                    frame["type"] == "result" && frame["local_command"] == "color"
                })
        });
        if color_set {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Worker did not finish /color: {}",
            String::from_utf8_lossy(&output)
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let append = |path: &Path, frame: &Value| {
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        std::io::Write::write_all(&mut file, format!("{frame}\n").as_bytes()).unwrap();
    };
    let reply = |text: String| json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}});
    let saved = (0..40)
        .map(|n| format!("Background row {n:02}\n"))
        .collect::<String>();
    append(&output_path, &reply(saved));
    let newer = (0..25)
        .map(|n| format!("Live row {n:02}\n"))
        .collect::<String>();
    let mut step = 0;
    let mut anchor = String::new();
    let output = drive_terminal(command(), &["attach", id], false, move |screen| {
        let ready = match step {
            0 => "Background row 39",
            1 => "Jump to bottom",
            2 | 3 => "1 new message",
            _ => "Live row 24",
        };
        let end = terminal_prompt(screen, ready)?;
        let rendered = end + terminal_prompt(&screen[end..], "\x1b[?2026l")?;
        let frame = String::from_utf8_lossy(&screen[..rendered]);
        let frame = &without_sgr(frame.rsplit_once("\x1b[2J")?.1);
        let keys = match step {
            0 => "\x1b[5~",
            1 => {
                anchor = frame
                    .split_once("\x1b[2;1H")?
                    .1
                    .split('\x1b')
                    .next()?
                    .to_owned();
                assert!(anchor.starts_with("Background row"), "{frame}");
                append(
                    &output_path,
                    &json!({
                        "type":"stream_event",
                        "event":{"delta":{"type":"text_delta","text":newer}}
                    }),
                );
                ""
            }
            2 => {
                assert!(frame.contains(&format!("\x1b[2;1H{anchor}")), "{frame}");
                append(&output_path, &reply(newer.clone()));
                ""
            }
            3 => {
                assert!(frame.contains(&format!("\x1b[2;1H{anchor}")), "{frame}");
                "\x1b[<0;4;20M\x1b[<0;4;20m"
            }
            _ => "\x1a",
        };
        step += 1;
        Some((rendered, keys.into()))
    });
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Live row 24"), "{screen}");
}
