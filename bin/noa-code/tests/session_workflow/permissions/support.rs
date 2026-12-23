use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

pub(super) fn fullscreen_permission(clicks: bool, steps: &[(&str, &str)]) -> (Workspace, Value) {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "terminal-write",
            "write",
            json!({"path":"note.txt","content":"Approved fixture"}),
        )]),
        reply("The write verdict was received.", "end_turn"),
    ]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("TERM", "xterm")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env("NOA_TEST_TERMINAL_COLUMNS", "100")
        .env("NO_COLOR", "1")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
    if !clicks {
        command.env("CLAUDE_CODE_DISABLE_MOUSE_CLICKS", "1");
    }
    let steps: Vec<_> = [("Enter send", "Write the fixture file.\r")]
        .into_iter()
        .chain(steps.iter().copied())
        .chain([
            ("The write verdict was received.", ""),
            ("Enter send", "/exit\r"),
        ])
        .collect();
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            r#"{"permissions":{"ask":["Write(./note.txt)"]}}"#,
        ],
        &steps,
        true,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let result = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().unwrap())
        .find(|result| result["tool_use_id"] == "terminal-write")
        .unwrap()
        .clone();
    (workspace, result)
}
