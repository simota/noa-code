#[cfg(target_os = "linux")]
use crate::support::cli::text;
#[cfg(target_os = "linux")]
use crate::support::renderer_fixtures::clipboard_helper;
#[cfg(target_os = "linux")]
use crate::support::renderer_fixtures::selection_reply;
#[cfg(target_os = "linux")]
use crate::support::renderer_fixtures::transcript_row;
#[cfg(target_os = "linux")]
use crate::support::terminal::drive_terminal;
#[cfg(target_os = "linux")]
use crate::support::terminal::terminal_prompt;
#[cfg(target_os = "linux")]
use crate::support::workspace::Workspace;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[test]
#[cfg(target_os = "linux")]
fn fullscreen_ctrl_click_opens_the_browser_and_reveals_only_local_permitted_files() {
    fullscreen_desktop_links_fixture(false);
}

#[test]
#[cfg(target_os = "linux")]
fn fullscreen_transcript_ctrl_click_opens_links_and_respects_workspace_permissions() {
    fullscreen_desktop_links_fixture(true);
}

#[cfg(target_os = "linux")]
fn fullscreen_desktop_links_fixture(review: bool) {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let outside = Workspace::new();
    let helpers = Workspace::new();
    let browser = helpers.path("browser.log");
    let file_manager = helpers.path("file-manager.log");
    std::fs::create_dir(workspace.path("src")).unwrap();
    std::fs::write(workspace.path("src/two, words.rs"), "Fixture source").unwrap();
    std::fs::write(workspace.path("blocked.rs"), "Protected fixture").unwrap();
    std::fs::write(outside.path("external.rs"), "Outside fixture").unwrap();
    std::os::unix::fs::symlink(outside.path("external.rs"), workspace.path("escape.rs")).unwrap();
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
    let (mut command, path) = selection_reply(
        &state,
        &workspace,
        "(https://example.test/Topic_(fixture)).\n[guide](https://example.test/docs?q=one&lang=ja)\n`src/two, words.rs:21`\n`blocked.rs`\n`escape.rs`\n\\\\server\\share\\unsafe.rs",
    );
    command
        .env("PATH", &helpers.0)
        .env("LINK_BROWSER_LOG", &browser)
        .env("LINK_FILE_MANAGER_LOG", &file_manager)
        .env("NO_COLOR", "1")
        .env("NOA_TEST_TERMINAL_COLUMNS", "80");
    let mut entered = !review;
    let mut sent = false;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
            "--settings",
            r#"{"permissions":{"deny":["Read(./blocked.rs)"]}}"#,
        ],
        true,
        move |screen| {
            if !entered {
                let end = terminal_prompt(screen, "Enter send")?;
                entered = true;
                return Some((end, "\x0f".into()));
            }
            if sent {
                let end = terminal_prompt(screen, "Enter send")?;
                return Some((end, "/exit\r".into()));
            }
            let end = terminal_prompt(screen, if review { "/ search" } else { "Enter send" })?;
            let frame = String::from_utf8_lossy(&screen[..end]);
            let row = |marker: &str| {
                if review {
                    let (_, body) = frame.rsplit_once("Conversation ·")?;
                    let row = body.split("\r\n").position(|line| line.contains(marker))?;
                    Some(row as u16 + 1)
                } else {
                    transcript_row(&screen[..end], marker)
                }
            };
            let url = row("https://example.test/Topic_(fixture)")?;
            let label = row("guide")?;
            let file = row("src/two, words.rs:21")?;
            let blocked = row("blocked.rs")?;
            let escape = row("escape.rs")?;
            let network = row("unsafe.rs")?;
            let finish = if review { "q" } else { "\x0c" };
            sent = true;
            Some((
                end,
                format!(
                    "\x1b[<0;3;{url}M\x1b[<0;3;{url}m\x1b[<16;3;{url}M\x1b[<48;4;{url}M\x1b[<16;3;{url}m\x1b[<16;3;{url}M\x1b[<16;3;{url}m\x1b[<16;3;{label}M\x1b[<16;3;{label}m\x1b[<16;6;{file}M\x1b[<16;6;{file}m\x1b[<16;3;{network}M\x1b[<16;3;{network}m\x1b[<16;5;{escape}M\x1b[<16;5;{escape}m\x1b[<16;5;{blocked}M\x1b[<16;5;{blocked}m{finish}"
                ),
            ))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && !(std::fs::read_to_string(&browser).is_ok_and(|text| text.lines().count() >= 2)
            && std::fs::read_to_string(&file_manager).is_ok_and(|text| text.ends_with("string:\n")))
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    let calls = std::fs::read_to_string(browser).expect("browser launched by Ctrl-click");
    let mut opened: Vec<_> = calls.lines().collect();
    opened.sort_unstable();
    assert_eq!(
        opened,
        [
            "https://example.test/Topic_(fixture)",
            "https://example.test/docs?q=one&lang=ja"
        ],
        "one browser activation per explicit click"
    );
    let calls = std::fs::read_to_string(file_manager).unwrap();
    let expected = reqwest::Url::from_file_path(workspace.path("src/two, words.rs"))
        .unwrap()
        .to_string()
        .replace(',', "%2C");
    assert_eq!(
        calls
            .lines()
            .filter(|arg| arg.starts_with("array:string:"))
            .collect::<Vec<_>>(),
        [format!("array:string:{expected}")]
    );
    assert!(calls.contains("org.freedesktop.FileManager1.ShowItems\n"));
    assert!(!screen.contains("File · src/two"));
}
