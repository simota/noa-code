use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::terminal::without_sgr;
use crate::support::workspace::Workspace;

#[test]
fn repl_shows_each_failure_retry_and_interrupt_as_one_block() {
    let body = r#"{"type":"error","error":{"type":"api_error","message":"Internal server error"}}"#;
    let failure = |wait: u32| {
        format!(
            "HTTP/1.1 500 Internal Server Error\r\ncontent-type: application/json\r\nretry-after: {wait}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    let server = FakeAnthropic::serving(vec![
        failure(0),
        failure(0),
        failure(0),
        failure(30),
        reply("Recovered after both.", "end_turn"),
    ]);
    let state = Workspace::new();
    let workspace = Workspace::new();
    let mut command = noa_code_command(Some(&server), None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CODE_MAX_RETRIES", "2")
        .env("NOA_TEST_TERMINAL_COLUMNS", "132")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let output = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[
            ("Enter send", "Run out of retries\r"),
            (
                "Failed  Model request failed: HTTP 500 api_error · Internal server error · 3 attempts",
                "",
            ),
            ("Enter send", "Stop during a retry\r"),
            ("Retrying  HTTP 500", "\x03"),
            (
                "Interrupted  Turn interrupted. Submit a new prompt to continue.",
                "",
            ),
            ("Enter send", "Carry on\r"),
            ("Recovered after both.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = without_sgr(&text(&output).1);
    assert_eq!(server.requests().len(), 5, "{screen}");
    assert_eq!(screen.matches("Retrying  HTTP 500").count(), 2, "{screen}");
    assert_eq!(
        screen.matches("Model request failed").count(),
        1,
        "{screen}"
    );
    assert_eq!(screen.matches("Turn interrupted").count(), 1, "{screen}");
    assert!(!screen.contains("noa-code: "), "{screen}");
}
