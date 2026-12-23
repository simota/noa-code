use crate::sessions;
use crate::tui::transcript::live::Live;
use noa_code_core::{Block, Message, Role};
use serde_json::json;

#[test]
fn live_shell_output_retains_a_valid_tail_and_releases_history() {
    let transcript = Live::default();
    let shell = transcript.start_shell("! fixture");
    shell.append(&"界".repeat(85_000));
    shell.append("\u{7}\nLatest output\n");
    let output = shell.output();
    assert!(output.starts_with("… earlier shell output omitted\n界"));
    assert!(output.ends_with("\nLatest output\n"));
    assert!(output.len() <= 240_000);
    assert!(!output.contains('\u{7}'));
    drop(transcript);
    shell.append("Detached output\n");
    assert!(shell.output().is_empty());
}

#[test]
fn subagent_side_context_includes_completed_tool_results_and_omits_partial_replies() {
    let transcript = Live::subagent();
    transcript.seed_history(&[Message {
        role: Role::User,
        blocks: vec![Block::Text("Find the setting.".into())],
    }]);
    let result = "The setting is in agent-config.toml.";
    transcript.message(&Message {
        role: Role::User,
        blocks: vec![Block::ToolResult {
            call_id: "read".into(),
            content: result.into(),
            parts: Vec::new(),
            is_error: false,
        }],
    });
    transcript.text("Unfinished model output.");
    assert_eq!(
        transcript.side_context().snapshot(),
        [
            Message {
                role: Role::User,
                blocks: vec![Block::Text("Find the setting.".into())],
            },
            Message {
                role: Role::User,
                blocks: vec![Block::Text(format!("Tool result: {result}"))],
            },
        ]
    );
}

#[test]
fn live_transcript_replaces_partial_output_and_associates_tool_results() {
    let live = Live::new(&sessions::ConversationState::new(None), None);
    live.text("abandoned response");
    live.reset_partial();
    live.text("a preview");
    assert!(
        live.0
            .lock()
            .unwrap()
            .plain_text()
            .contains("Assistant · streaming\na preview")
    );
    live.message(&Message {
        role: Role::Assistant,
        blocks: vec![
            Block::Text("completed answer".into()),
            Block::ToolCall {
                id: "call".into(),
                name: "glob".into(),
                input: json!({"pattern":"*.txt"}),
            },
        ],
    });
    live.message(&Message {
        role: Role::User,
        blocks: vec![Block::ToolResult {
            call_id: "call".into(),
            content: "Found example.txt".into(),
            parts: Vec::new(),
            is_error: false,
        }],
    });
    let transcript = live.0.lock().unwrap();
    let display = transcript.plain_text();
    assert!(!display.contains("streaming"));
    assert!(!display.contains("abandoned response"));
    assert!(display.contains("completed answer"));
    assert!(display.contains("Tool · glob · Assistant"));
    assert!(display.contains("glob · result\nFound example.txt"));
}
