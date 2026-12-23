use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::sse_reply;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::json;

const LEAVE_ALTERNATE_SCREEN: &str = "\x1b[?1049l";

#[test]
fn fullscreen_turn_stays_on_the_alternate_screen_while_the_reply_streams() {
    let workspace = Workspace::new();
    let server =
        FakeAnthropic::answering(&["First streamed paragraph.\n\nSecond streamed paragraph."]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env("TERM", "xterm");
    let output = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[
            ("Fullscreen ·", "Stream a reply\r"),
            ("Turn completed", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    let submitted = screen.find("Stream a reply").expect("submitted prompt");
    let completed = submitted
        + screen[submitted..]
            .find("Turn completed")
            .expect("completed turn");
    let turn = &screen[submitted..completed];
    assert!(
        screen[completed..].contains("Second streamed paragraph."),
        "{screen}"
    );
    assert!(!turn.contains("First streamed paragraph.\r\n"), "{turn:?}");
    assert!(
        turn.matches(LEAVE_ALTERNATE_SCREEN).count() <= 2,
        "{turn:?}"
    );
}

#[test]
fn fullscreen_thinking_folds_and_alt_o_expands_every_disclosure() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![sse_reply(&[
        json!({"type":"message_start","message":{"usage":{}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Hidden first thought\nHidden second thought"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"fixture"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Visible answer."}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
        json!({"type":"message_stop"}),
    ])]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env("TERM", "xterm");
    let output = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[
            ("Alt+O expand", "Think first\r"),
            ("… +2 lines", ""),
            ("Enter send", "\x1bo"),
            ("Hidden second thought", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    let folded = screen.find("… +2 lines").expect("folded thinking");
    assert!(
        !screen[..folded].contains("Hidden first thought"),
        "{screen}"
    );
    assert!(screen[folded..].contains("[−] Thinking"), "{screen}");
}
