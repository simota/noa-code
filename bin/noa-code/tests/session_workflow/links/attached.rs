#[cfg(target_os = "linux")]
use crate::support::cli::noa_code_command;
#[cfg(target_os = "linux")]
use crate::support::cli::text;
#[cfg(target_os = "linux")]
use crate::support::fake_anthropic::FakeAnthropic;
#[cfg(target_os = "linux")]
use crate::support::renderer_fixtures::clipboard_helper;
#[cfg(target_os = "linux")]
use crate::support::renderer_fixtures::transcript_row;
#[cfg(target_os = "linux")]
use crate::support::replies::reply;
#[cfg(target_os = "linux")]
use crate::support::terminal::drive_terminal;
#[cfg(target_os = "linux")]
use crate::support::terminal::terminal_prompt;
#[cfg(target_os = "linux")]
use crate::support::workspace::Workspace;
#[cfg(target_os = "linux")]
use serde_json::json;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[test]
#[cfg(target_os = "linux")]
fn attached_terminal_ctrl_click_opens_links_with_the_workers_read_permissions() {
    attached_desktop_links_fixture(false, false);
}

#[test]
#[cfg(target_os = "linux")]
fn attached_terminal_ctrl_click_preserves_inline_read_restrictions_after_restart() {
    attached_desktop_links_fixture(true, false);
}

#[test]
#[cfg(target_os = "linux")]
fn attached_terminal_transcript_opens_links_with_the_workers_read_permissions() {
    attached_desktop_links_fixture(false, true);
}

#[cfg(target_os = "linux")]
fn attached_desktop_links_fixture(restart: bool, review: bool) {
    let id = "7396fdd0-e6f6-4480-82b1-99000cd02454";
    let state = Workspace::new();
    let workspace = Workspace::new();
    let attach_directory = Workspace::new();
    let helpers = Workspace::new();
    let browser = helpers.path("browser.log");
    let file_manager = helpers.path("file-manager.log");
    std::fs::write(workspace.path("worker file.rs"), "Worker fixture").unwrap();
    std::fs::write(attach_directory.path("worker file.rs"), "Attach fixture").unwrap();
    std::fs::write(workspace.path("blocked.rs"), "Restricted fixture").unwrap();
    std::os::unix::fs::symlink(
        attach_directory.path("worker file.rs"),
        workspace.path("escape.rs"),
    )
    .unwrap();
    clipboard_helper(
        &helpers,
        "xdg-open",
        r#"printf '%s\n' "$@" >> "$LINK_BROWSER_LOG""#,
    );
    clipboard_helper(
        &helpers,
        "dbus-send",
        r#"printf '%s\n' "$@" >> "$LINK_FILE_MANAGER_LOG""#,
    );
    let server = FakeAnthropic::serving(vec![reply(
        "[guide](https://example.test/attached)\n`worker file.rs:4`\n`blocked.rs`\n`escape.rs`\n\\\\server\\share\\unsafe.rs",
        "end_turn",
    )]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .env("NO_COLOR", "1")
            .env("NOA_TEST_TERMINAL_COLUMNS", "100")
            .env_remove("TERM_PROGRAM")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
        command
    };
    let start = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--settings",
            r#"{"permissions":{"deny":["Read(./blocked.rs)"]}}"#,
            "Show the worker fixture links.",
        ])
        .output()
        .unwrap();
    assert!(start.status.success(), "{}", text(&start).1);
    if restart {
        let job = state.path(&format!("noa-code/background-sessions/{id}"));
        let run = std::fs::read_to_string(job.join("current")).unwrap();
        let result = job.join(format!("run-{run}/last-result.json"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !result.is_file() {
            assert!(
                Instant::now() < deadline,
                "The worker did not finish its first turn."
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let stopped = command().args(["stop", id]).output().unwrap();
        assert!(stopped.status.success(), "{}", text(&stopped).1);
        std::fs::write(
            state.path(".claude.json"),
            json!({"projects":{workspace.0.to_str().unwrap():{"hasTrustDialogAccepted":true}}})
                .to_string(),
        )
        .unwrap();
    }
    let mut attach = command();
    let path = std::env::var_os("PATH").unwrap();
    let path = std::env::join_paths(
        std::iter::once(helpers.0.clone()).chain(std::env::split_paths(&path)),
    )
    .unwrap();
    attach
        .current_dir(&attach_directory.0)
        .env("PATH", path)
        .env("LINK_BROWSER_LOG", &browser)
        .env("LINK_FILE_MANAGER_LOG", &file_manager);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut entered = !review;
        let mut sent = false;
        let mut left = false;
        drive_terminal(attach, &["attach", id], true, move |screen| {
            if left {
                let end = terminal_prompt(screen, "noa-code> review draft")?;
                return Some((end, "\x1a".into()));
            }
            if sent {
                let end = terminal_prompt(screen, "Cannot open link:")?;
                if review {
                    left = true;
                    return Some((end, "\x0f".into()));
                }
                return Some((end, "\x1a".into()));
            }
            let start = terminal_prompt(screen, "unsafe.rs")?;
            if !entered {
                let end = start + terminal_prompt(&screen[start..], "noa-code> ")?;
                entered = true;
                return Some((end, "review draft\x0f".into()));
            }
            let footer = if review { "/ search" } else { "noa-code> " };
            let end = start + terminal_prompt(&screen[start..], footer)?;
            let frame = &screen[..end];
            let row = |marker| {
                if review {
                    let frame = String::from_utf8_lossy(frame);
                    let (_, body) = frame.rsplit_once("Conversation ·")?;
                    let row = body.split("\r\n").position(|line| line.contains(marker))?;
                    Some(row as u16 + 1)
                } else {
                    transcript_row(frame, marker)
                }
            };
            let url = row("guide")?;
            let file = row("worker file.rs:4")?;
            let blocked = row("blocked.rs")?;
            let escape = row("escape.rs")?;
            let network = row("unsafe.rs")?;
            let click = |column, row| format!("\x1b[<16;{column};{row}M\x1b[<16;{column};{row}m");
            sent = true;
            Some((
                end,
                format!(
                    "\x1b[<0;3;{url}M\x1b[<0;3;{url}m\x1b[<16;3;{url}M\x1b[<48;4;{url}M\x1b[<16;3;{url}m{}{}{}{}{}",
                    click(3, url),
                    click(6, file),
                    click(5, blocked),
                    click(5, escape),
                    click(3, network),
                ),
            ))
        })
    }));
    let stopped = command().args(["stop", id]).output().unwrap();
    let terminal = result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    let screen = text(&terminal).1;
    assert!(terminal.status.success(), "{screen}");
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && !(browser.is_file()
            && std::fs::read_to_string(&file_manager).is_ok_and(|text| text.ends_with("string:\n")))
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        std::fs::read_to_string(browser).unwrap(),
        "https://example.test/attached\n"
    );
    let calls = std::fs::read_to_string(file_manager).unwrap();
    let expected = reqwest::Url::from_file_path(workspace.path("worker file.rs")).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|arg| arg.starts_with("array:string:"))
            .collect::<Vec<_>>(),
        [format!("array:string:{expected}")]
    );
    assert_eq!(server.requests().len(), 1);
}
