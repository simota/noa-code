use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use std::process::Output;

const ENTER_ALTERNATE_SCREEN: &str = "\x1b[?1049h";
const LEAVE_ALTERNATE_SCREEN: &str = "\x1b[?1049l";

fn fullscreen_session(server: &FakeAnthropic, steps: &[(&str, &str)]) -> Output {
    let workspace = Workspace::new();
    let mut command = noa_code_command(Some(server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env("TERM", "xterm");
    terminal_sequence_with_stdout(command, &["--trust-project-instructions"], steps, true)
}

fn alternate_frames(screen: &str) -> Vec<&str> {
    screen
        .split(ENTER_ALTERNATE_SCREEN)
        .skip(1)
        .map(|frame| {
            frame
                .split_once(LEAVE_ALTERNATE_SCREEN)
                .map_or(frame, |(frame, _)| frame)
        })
        .collect()
}

#[test]
fn fullscreen_failures_stay_in_the_conversation_with_the_next_step() {
    let server = FakeAnthropic::serving(vec![
        "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{\"type\":\"error\",\"error\":{\"type\":\"authentication_error\",\"message\":\"invalid x-api-key\"}}".into(),
    ]);
    let output = fullscreen_session(
        &server,
        &[
            ("Fullscreen ·", "Fail once\r"),
            ("■ STOPPED", "/effort status\r"),
            ("/effort status", ""),
            ("Enter send", "/exit\r"),
        ],
    );
    let (_, screen) = text(&output);
    let frames = alternate_frames(&screen);
    assert!(
        frames.iter().any(|frame| frame.contains("Fail once")
            && frame.contains("invalid x-api-key")
            && frame.contains("Check the provider API key")),
        "{screen}"
    );
}

#[test]
fn fullscreen_command_results_stay_in_the_conversation_and_in_the_scrollback() {
    let server = FakeAnthropic::answering(&[]);
    let output = fullscreen_session(
        &server,
        &[
            ("Fullscreen ·", "/save\r"),
            ("Use /save <path>", ""),
            ("Enter send", "/stauts\r"),
            ("Did you mean /status?", ""),
            ("Enter send", "\x15/exit\r"),
        ],
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    let frames = alternate_frames(&screen);
    assert!(
        frames
            .iter()
            .any(|frame| frame.contains("Use /save <path>")),
        "{screen}"
    );
    assert!(
        screen
            .split(LEAVE_ALTERNATE_SCREEN)
            .skip(1)
            .filter_map(|rest| rest.split(ENTER_ALTERNATE_SCREEN).next())
            .any(|scrollback| scrollback.contains("Use /save <path>")),
        "{screen}"
    );
    assert!(server.requests().is_empty());
}

#[test]
fn fullscreen_directory_change_continues_the_conversation_in_the_new_process() {
    let server = FakeAnthropic::answering(&["Before the move.", "After the move."]);
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path("nested")).unwrap();
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", workspace.path("state"))
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env("TERM", "xterm");
    let output = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[
            ("Fullscreen ·", "First request\r"),
            ("Before the move.", ""),
            ("Enter send", "/cd nested\r"),
            ("Type yes to confirm:", "yes\r"),
            ("nested", ""),
            ("Enter send", "Second request\r"),
            ("After the move.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    let requests = server.requests();
    let history = requests.last().unwrap()["messages"].to_string();
    assert!(history.contains("First request"), "{history}");
    assert!(history.contains("Second request"), "{history}");
}

#[test]
fn inline_command_results_name_their_command_and_mark_failures() {
    let server = FakeAnthropic::answering(&[]);
    let workspace = Workspace::new();
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("NO_COLOR", "1")
        .env("TERM", "xterm");
    let output = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[
            ("Enter send", "/add-dir missing-folder\r"),
            (
                "› /add-dir missing-folder\r\n✗ Cannot add directory \"missing-folder\": No such file or directory\r\n",
                "",
            ),
            ("Enter send", "/save\r"),
            ("› /save\r\nUse /save <path>\r\n", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("os error"), "{screen}");
    assert!(server.requests().is_empty());
}

#[test]
fn leaving_fullscreen_keeps_the_reply_and_the_resume_command_in_the_terminal() {
    let server = FakeAnthropic::answering(&["The reply outlives the screen."]);
    let output = fullscreen_session(
        &server,
        &[
            ("Fullscreen ·", "Say something\r"),
            ("done ", ""),
            ("Enter send", "\x03"),
            ("Press Ctrl+C again to exit", ""),
            ("Enter send", "/exit\r"),
        ],
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    let main_screen: String = screen
        .split(ENTER_ALTERNATE_SCREEN)
        .map(|part| {
            part.split_once(LEAVE_ALTERNATE_SCREEN)
                .map_or("", |(_, main)| main)
        })
        .collect();
    assert!(
        main_screen.contains("The reply outlives the screen."),
        "{screen}"
    );
    assert!(main_screen.contains("--resume "), "{screen}");
}
