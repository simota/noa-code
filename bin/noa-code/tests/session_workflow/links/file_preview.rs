use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::diff_fixtures::linked_worktree_with_diff;
use crate::support::diff_fixtures::worktree_with_diff;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::renderer_fixtures::transcript_row;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn attached_terminal_file_preview_uses_the_workers_checkout_and_read_permissions() {
    let state = Workspace::new();
    let repository = Workspace::new();
    let workspace = Workspace::new();
    let attach_directory = Workspace::new();
    linked_worktree_with_diff(&repository, &workspace);
    let contents: String = (1..45)
        .map(|line| format!("Attached sidebar fixture line {line:02}\n"))
        .collect();
    std::fs::write(workspace.path("preview.txt"), &contents).unwrap();
    std::fs::write(
        attach_directory.path("preview.txt"),
        "Attach directory fixture\n",
    )
    .unwrap();
    std::fs::write(workspace.path("blocked.txt"), "Denied sidebar fixture\n").unwrap();
    std::fs::write(workspace.path("tool.txt"), "Read tool sidebar fixture\n").unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("preview-tool", "read", json!({"path":"tool.txt"}))]),
        reply("See `preview.txt:24`.\nSee `blocked.txt`.", "end_turn"),
    ]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .env("NO_COLOR", "1")
            .env("NOA_TEST_TERMINAL_COLUMNS", "132")
            .env_remove("TERM_PROGRAM")
            .env_remove("CLAUDE_CODE_SCROLL_SPEED")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
        command
    };
    let started = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--settings",
            r#"{"permissions":{"deny":["Read(./blocked.txt)"]}}"#,
            "Show file preview links.",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let (stdout, _) = text(&started);
    let id = stdout.split_whitespace().last().unwrap();
    let mut attach = command();
    attach.current_dir(&attach_directory.0);
    let terminal = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut step = 0;
        drive_terminal(attach, &["attach", id], true, move |screen| {
            let click = |column, row| format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m");
            let (end, keys) = match step {
                0 => {
                    let start = terminal_prompt(screen, "blocked.txt")?;
                    let end = start + terminal_prompt(&screen[start..], "noa-code> ")?;
                    let row = transcript_row(&screen[..end], "preview.txt:24")?;
                    (end, format!("Keep draft{}", click(8, row)))
                }
                1 => (
                    terminal_prompt(screen, "24 │ Attached sidebar fixture line 24")?,
                    "\x1b[<65;95;5M".into(),
                ),
                2 => {
                    let start = terminal_prompt(screen, "44 │ Attached sidebar fixture line 44")?;
                    let end = start + terminal_prompt(&screen[start..], "\x1b[?2026l")?;
                    (end, click(131, 1))
                }
                3 => {
                    let end = terminal_prompt(screen, "noa-code> Keep draft")?;
                    let row = transcript_row(&screen[..end], "tool.txt")?;
                    (end, click(11, row))
                }
                4 => {
                    let start = terminal_prompt(screen, "1 │ Read tool sidebar fixture")?;
                    let end = start + terminal_prompt(&screen[start..], "\x1b[?2026l")?;
                    (end, click(131, 1))
                }
                5 => {
                    let end = terminal_prompt(screen, "noa-code> Keep draft")?;
                    let row = transcript_row(&screen[..end], "blocked.txt")?;
                    (end, click(8, row))
                }
                6 => (
                    terminal_prompt(screen, "Cannot preview file: permission denied")?,
                    "\x1a".into(),
                ),
                _ => return None,
            };
            step += 1;
            Some((end, keys))
        })
    }));
    let stopped = command().args(["stop", id]).output().unwrap();
    let terminal = terminal.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    let screen = text(&terminal).1;
    assert!(terminal.status.success(), "{screen}");
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    assert!(screen.contains("File · preview.txt"), "{screen}");
    assert!(screen.contains("File · tool.txt"), "{screen}");
    assert!(!screen.contains("Denied sidebar fixture"), "{screen}");
    assert!(!screen.contains("Attach directory fixture"), "{screen}");
    let logs = command().args(["logs", id]).output().unwrap();
    assert!(logs.status.success(), "{}", text(&logs).1);
    assert!(!text(&logs).0.contains("Attached sidebar fixture line"));
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn fullscreen_file_preview_opens_a_link_at_its_line_and_keeps_the_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    worktree_with_diff(&workspace);
    std::fs::create_dir(workspace.path("src")).unwrap();
    let contents: String = (1..45)
        .map(|line| format!("Local sidebar fixture line {line:02}\n"))
        .collect();
    std::fs::write(workspace.path("src/preview.txt"), &contents).unwrap();
    let (mut command, path) = selection_reply(
        &state,
        &workspace,
        "See `src/preview.txt:24` for the details.",
    );
    command
        .env("NOA_TEST_TERMINAL_COLUMNS", "132")
        .env("NO_COLOR", "1")
        .env_remove("TERM_PROGRAM")
        .env_remove("CLAUDE_CODE_SCROLL_SPEED");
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
            let marker = match step {
                0 => "Fullscreen ·",
                1 | 4 => "Session changes",
                2 => "24 │ Local sidebar fixture line 24",
                3 => "41 │ Local sidebar fixture line 41",
                _ => return None,
            };
            let start = terminal_prompt(screen, marker)?;
            let end = start + terminal_prompt(&screen[start..], "Enter send")?;
            let keys = match step {
                0 => "/diff\r".into(),
                1 => {
                    let row = transcript_row(&screen[..end], "src/preview.txt:24")?;
                    format!("Keep draft\x1b[<0;9;{row}M\x1b[<0;9;{row}m")
                }
                2 => "\x1b[<65;95;5M".into(),
                3 => "\x1b[<0;131;1M\x1b[<0;131;1m".into(),
                4 => "\x03/exit\r".into(),
                _ => return None,
            };
            step += 1;
            Some((end, keys))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("File · src/preview.txt"), "{screen}");
    assert!(
        screen.contains("24 │ Local sidebar fixture line 24"),
        "{screen}"
    );
    assert!(screen.contains("› Keep draft"), "{screen}");
    let (before_preview, after_opening) = screen.split_once("File · src/preview.txt").unwrap();
    assert!(
        before_preview.contains("Session changes"),
        "{before_preview}"
    );
    let (_, after_scrolling) = after_opening
        .rsplit_once("41 │ Local sidebar fixture line 41")
        .unwrap();
    assert!(
        after_scrolling.contains("Session changes"),
        "{after_scrolling}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(
        std::fs::read_to_string(workspace.path("src/preview.txt")).unwrap(),
        contents
    );
}

#[test]
fn fullscreen_file_preview_refuses_a_path_denied_by_read_permissions() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    worktree_with_diff(&workspace);
    std::fs::write(
        workspace.path("blocked.txt"),
        "Denied sidebar fixture text\n",
    )
    .unwrap();
    let (mut command, path) =
        selection_reply(&state, &workspace, "See `blocked.txt` for the details.");
    command.env("NOA_TEST_TERMINAL_COLUMNS", "132");
    let mut clicked = false;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
            "--settings",
            r#"{"permissions":{"deny":["Read(./blocked.txt)"]}}"#,
        ],
        true,
        move |screen| {
            let end = terminal_prompt(screen, "Enter send")?;
            if clicked {
                Some((end, "/exit\r".into()))
            } else {
                let row = transcript_row(&screen[..end], "blocked.txt")?;
                clicked = true;
                Some((end, format!("\x1b[<0;9;{row}M\x1b[<0;9;{row}m\x0c")))
            }
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Cannot preview file"), "{screen}");
    assert!(!screen.contains("Denied sidebar fixture text"), "{screen}");
}
