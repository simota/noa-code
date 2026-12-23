use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal_with_input_for;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::time::Duration;

#[test]
fn attached_goal_shows_worker_notices_and_can_be_cleared_after_reattaching() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "a69fc251-2f6d-48dd-b553-012db9de7bf8";
    std::fs::write(
        state.path(".claude.json"),
        json!({"projects":{workspace.0.to_str().unwrap(): {"hasTrustDialogAccepted":true}}})
            .to_string(),
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    let launched = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "/goal Confirm six tests pass",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{}", text(&launched).1);
    let first = terminal_sequence(command(), &["attach", id], &[("Goal paused:", "\x1a")]);
    let first_screen = text(&first).1;
    assert!(first.status.success(), "{first_screen}");
    assert!(
        first_screen.contains("Goal active: Confirm six tests pass"),
        "{first_screen}"
    );
    assert!(first_screen.contains("Goal active ·"), "{first_screen}");

    let second = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("Goal active ·", "/goal clear\r"),
            ("Goal cleared: Confirm six tests pass", "\x1a"),
        ],
    );
    let second_screen = text(&second).1;
    assert!(second.status.success(), "{second_screen}");
    let last_frame = second_screen.rsplit("\x1b[2J").next().unwrap();
    assert!(
        last_frame.contains("Goal cleared: Confirm six tests pass"),
        "{last_frame}"
    );
    assert!(!last_frame.contains("Goal active ·"), "{last_frame}");

    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let log = command().args(["logs", id]).output().unwrap();
    assert!(log.status.success(), "{}", text(&log).1);
    assert!(text(&log).0.contains("Goal paused:"));
}

#[test]
fn attached_goal_retries_transport_failures_but_waits_while_detached() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "be7295df-ad4d-49db-9eec-48c4dfe4a22a";
    std::fs::write(
        state.path(".claude.json"),
        json!({"projects":{workspace.0.to_str().unwrap(): {"hasTrustDialogAccepted":true}}})
            .to_string(),
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:0")
            .env("NO_PROXY", "127.0.0.1")
            .env("CLAUDE_CODE_MAX_RETRIES", "1")
            .env("CLAUDE_CODE_GOAL_CHECKIN_MINUTES", "30")
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    let launched = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "/autocompact",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{}", text(&launched).1);
    let mut steps = [
        ("noa-code> ", "/goal Confirm six tests pass\r"),
        ("Goal active ·", "/goal\r"),
        ("Tokens: 0", ""),
        ("in 5s.", "\x1a"),
    ]
    .into_iter()
    .peekable();
    let first = drive_terminal_with_input_for(
        command(),
        &["attach", id],
        false,
        Duration::from_secs(25),
        move |screen| {
            let (label, input) = *steps.peek()?;
            let end = terminal_prompt(screen, label)?;
            steps.next();
            Some((end, input.into()))
        },
    );
    let first_screen = text(&first).1;
    assert!(first.status.success(), "{first_screen}");
    let status = first_screen.find("Tokens: 0").unwrap();
    let retry = first_screen.find("in 5s.").unwrap();
    assert!(status < retry, "{first_screen}");

    std::thread::sleep(Duration::from_millis(5300));
    let log = command().args(["logs", id]).output().unwrap();
    assert!(log.status.success(), "{}", text(&log).1);
    let log = text(&log).0;
    assert!(log.contains("Retrying in 5s."), "{log}");
    assert!(!log.contains("Retrying the active goal."), "{log}");

    let second = drive_terminal_with_input_for(
        command(),
        &["attach", id],
        false,
        Duration::from_secs(25),
        |screen| terminal_prompt(screen, "in 10s.").map(|end| (end, "\x1a".into())),
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let screen = text(&second).1;
    assert!(second.status.success(), "{screen}");
    assert!(screen.contains("Retrying the active goal."), "{screen}");
    assert!(screen.contains("in 10s."), "{screen}");
}
