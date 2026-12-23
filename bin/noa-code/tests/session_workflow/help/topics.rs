use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;

#[test]
fn terminal_help_opens_a_dismissible_topic_from_the_prompt() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let output = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[
            ("Enter send", "/help add-dir\r"),
            ("Esc closes", "\x1b"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Session help"), "{screen}");
    assert!(screen.contains("/add-dir <path>"), "{screen}");
    assert!(screen.contains("\x1b[?1049h"), "{screen}");
    assert!(screen.contains("\x1b[?1049l"), "{screen}");
}
