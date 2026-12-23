use crate::support::cli::text;
use crate::support::renderer_fixtures::clipboard_helper;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::renderer_fixtures::transcript_row;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
#[cfg(not(target_os = "macos"))]
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
#[cfg(not(target_os = "macos"))]
use std::path::Path;
#[cfg(not(target_os = "macos"))]
use std::process::Command;

#[test]
#[cfg(not(target_os = "macos"))]
fn terminal_clipboard_wayland_copies_utf8_to_both_selections() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let helpers = Workspace::new();
    clipboard_helper(
        &helpers,
        "wl-copy",
        r#"case "$*" in
    "--type text/plain;charset=utf-8") /bin/cat > "$CLIPBOARD_TEST_OUTPUT" ;;
    "--primary --type text/plain;charset=utf-8") /bin/cat > "$CLIPBOARD_TEST_OUTPUT.primary" ;;
    *) exit 2 ;;
esac"#,
    );
    let destination = helpers.path("copied");
    let (mut command, path) = selection_reply(&state, &workspace, "Clipboard 日本語");
    command
        .env_remove("SSH_CLIENT")
        .env("PATH", &helpers.0)
        .env("WAYLAND_DISPLAY", "fixture-wayland")
        .env("CLIPBOARD_TEST_OUTPUT", &destination);
    let screen = clipboard_reply(command, &path);
    assert_eq!(
        std::fs::read_to_string(&destination).ok().as_deref(),
        Some("Clipboard 日本語"),
        "{screen}"
    );
    assert_eq!(
        std::fs::read_to_string(helpers.path("copied.primary")).unwrap(),
        "Clipboard 日本語"
    );
    assert!(!screen.contains("\x1b]52;"), "{screen}");
}

#[test]
fn terminal_clipboard_ssh_routes_mouse_selection_through_tmux() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let helpers = Workspace::new();
    clipboard_helper(
        &helpers,
        "tmux",
        r#"[ "$*" = 'load-buffer -w -' ] || exit 2
/bin/cat > "$CLIPBOARD_TEST_OUTPUT""#,
    );
    clipboard_helper(
        &helpers,
        "wl-copy",
        r#"/bin/cat > "$CLIPBOARD_TEST_OUTPUT.wayland""#,
    );
    let destination = helpers.path("copied");
    let (mut command, path) = selection_reply(&state, &workspace, "Copy 界x this");
    command
        .env("PATH", &helpers.0)
        .env("TMUX", "fixture-tmux")
        .env("SSH_CONNECTION", "fixture-ssh")
        .env("WAYLAND_DISPLAY", "fixture-wayland")
        .env("CLIPBOARD_TEST_OUTPUT", &destination);
    let copied = destination.clone();
    let mut sent = false;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        true,
        move |screen| {
            let end = terminal_prompt(screen, "Enter send")?;
            if sent {
                return Some((end, "/exit\r".into()));
            }
            let row = transcript_row(&screen[..end], "Copy 界x this")?;
            sent = true;
            Some((
                end,
                format!("\x1b[<0;7;{row}M\x1b[<32;8;{row}M\x1b[<0;8;{row}m"),
            ))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(
        std::fs::read_to_string(copied).ok().as_deref(),
        Some("界x"),
        "{screen}"
    );
    assert!(!helpers.path("copied.wayland").exists());
    assert!(!screen.contains("\x1b]52;"), "{screen}");
}

#[test]
#[cfg(not(target_os = "macos"))]
fn terminal_clipboard_falls_back_to_osc52_when_the_helper_refuses_the_selection() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let helpers = Workspace::new();
    clipboard_helper(
        &helpers,
        "wl-copy",
        "printf attempted > \"$CLIPBOARD_TEST_OUTPUT\"\nexit 1",
    );
    let destination = helpers.path("attempted");
    let (mut command, path) = selection_reply(&state, &workspace, "Clipboard 日本語");
    command
        .env_remove("SSH_CLIENT")
        .env("PATH", &helpers.0)
        .env("WAYLAND_DISPLAY", "fixture-wayland")
        .env("CLIPBOARD_TEST_OUTPUT", &destination);
    let screen = clipboard_reply(command, &path);
    assert!(destination.exists(), "{screen}");
    assert!(
        screen.contains("\x1b]52;c;Q2xpcGJvYXJkIOaXpeacrOiqng==\x07"),
        "{screen}"
    );
}

#[test]
#[cfg(not(target_os = "macos"))]
fn terminal_clipboard_falls_back_when_a_helper_keeps_stdin_open() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let helpers = Workspace::new();
    clipboard_helper(
        &helpers,
        "wl-copy",
        "printf started > \"$CLIPBOARD_TEST_OUTPUT\"\nexec /bin/sleep 20",
    );
    let destination = helpers.path("started");
    let (mut command, path) = selection_reply(&state, &workspace, "Clipboard 日本語");
    command
        .env_remove("SSH_CLIENT")
        .env("PATH", &helpers.0)
        .env("WAYLAND_DISPLAY", "fixture-wayland")
        .env("CLIPBOARD_TEST_OUTPUT", &destination);
    let screen = clipboard_reply(command, &path);
    assert!(destination.exists(), "{screen}");
    assert!(
        screen.contains("\x1b]52;c;Q2xpcGJvYXJkIOaXpeacrOiqng==\x07"),
        "{screen}"
    );
}

#[test]
#[cfg(not(target_os = "macos"))]
fn terminal_clipboard_x11_uses_xsel_when_xclip_cannot_claim_the_selection() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let helpers = Workspace::new();
    clipboard_helper(&helpers, "xclip", "exit 1");
    clipboard_helper(
        &helpers,
        "xsel",
        r#"case "$*" in
    "--input --clipboard") /bin/cat > "$CLIPBOARD_TEST_OUTPUT" ;;
    "--input --primary") /bin/cat > "$CLIPBOARD_TEST_OUTPUT.primary" ;;
    *) exit 2 ;;
esac"#,
    );
    let destination = helpers.path("copied");
    let (mut command, path) = selection_reply(&state, &workspace, "Clipboard 日本語");
    command
        .env_remove("SSH_CLIENT")
        .env("PATH", &helpers.0)
        .env("DISPLAY", ":42")
        .env("CLIPBOARD_TEST_OUTPUT", &destination);
    let screen = clipboard_reply(command, &path);
    assert_eq!(
        std::fs::read_to_string(destination).unwrap(),
        "Clipboard 日本語"
    );
    assert_eq!(
        std::fs::read_to_string(helpers.path("copied.primary")).unwrap(),
        "Clipboard 日本語"
    );
    assert!(!screen.contains("\x1b]52;"), "{screen}");
}

#[cfg(not(target_os = "macos"))]
fn clipboard_reply(command: Command, path: &Path) -> String {
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        &[("Enter send", "/copy\r"), ("Enter send", "/exit\r")],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    screen
}
