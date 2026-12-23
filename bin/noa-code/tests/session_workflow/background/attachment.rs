use crate::support::cli::offline_command;
use crate::support::cli::private;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::os::unix::fs::DirBuilderExt;

#[test]
fn stopped_attachment_displays_saved_conversation_before_and_during_live_output() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "fbe146b5-5706-4754-8a34-77c2b057891d";
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    drop(
        Session::save(
            &transcript,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-opus-4-6".into(),
                effort: "medium".into(),
                permissions: "workspace-write".into(),
                compaction: true,
                system: "Saved attachment fixture".into(),
                agent: None,
            },
            &[
                Message {
                    role: Role::User,
                    blocks: vec![Block::Text("Saved request: check the build.".into())],
                },
                Message {
                    role: Role::Assistant,
                    blocks: vec![Block::ToolCall {
                        id: "saved-glob".into(),
                        name: "Glob".into(),
                        input: json!({"pattern":"Cargo.toml"}),
                    }],
                },
                Message {
                    role: Role::User,
                    blocks: vec![Block::ToolResult {
                        call_id: "saved-glob".into(),
                        content: "Saved tool result: Cargo.toml".into(),
                        parts: Vec::new(),
                        is_error: false,
                    }],
                },
                Message {
                    role: Role::Assistant,
                    blocks: vec![
                        Block::Opaque {
                            provider: noa_code_core::Provider::Anthropic,
                            raw: json!({"type":"redacted_thinking","data":"hidden-fixture"}),
                        },
                        Block::Text("Saved reply: the build succeeded.".into()),
                    ],
                },
            ],
            Some(&StopReason::EndTurn),
        )
        .unwrap(),
    );
    let original = std::fs::read(&transcript).unwrap();
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&job)
        .unwrap();
    std::fs::write(
        job.join("job.json"),
        json!({
            "id":&id[..8], "sessionId":id, "kind":"background",
            "name":"Saved attachment", "cwd":workspace.0,
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        state.path(".claude.json"),
        json!({"projects":{
            workspace.0.to_str().unwrap(): {"hasTrustDialogAccepted":true}
        }})
        .to_string(),
    )
    .unwrap();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let output = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "/export\r"),
            ("Select with numbers [1-2]", "2\r"),
            ("Save transcript to a new file", "background.txt\r"),
            ("Transcript written to", "/color blue\r"),
            ("Session color set to: blue", "\x1a"),
        ],
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    assert!(output.status.success(), "{}", text(&output).1);
    let screen = text(&output).1;
    let destination = workspace.path("background.txt");
    assert!(private(&destination));
    let exported = std::fs::read_to_string(destination).unwrap();
    assert!(exported.contains("Saved request: check the build."));
    assert!(exported.contains("Saved tool result: Cargo.toml"));
    assert!(exported.contains("Saved reply: the build succeeded."));
    assert!(!exported.contains("hidden-fixture"));
    assert!(!exported.contains("/export"));
    let mut frames = screen.split("\x1b[?2026h").skip(1);
    let first = frames.next().unwrap();
    let updated = frames
        .find(|frame| frame.contains("Session color set to: blue"))
        .unwrap();
    for frame in [first, updated] {
        let frame = &frame.replace("\x1b[4m", "").replace("\x1b[24m", "");
        let request = "Saved request: check the build.";
        let tool_result = "Saved tool result: Cargo.toml";
        let reply = "Saved reply: the build succeeded.";
        assert_eq!(frame.matches(request).count(), 1, "{frame}");
        assert_eq!(frame.matches(tool_result).count(), 1, "{frame}");
        assert_eq!(frame.matches(reply).count(), 1, "{frame}");
        assert!(frame.find(request).unwrap() < frame.find(tool_result).unwrap());
        assert!(frame.find(tool_result).unwrap() < frame.find(reply).unwrap());
        assert!(!frame.contains("hidden-fixture"), "{frame}");
    }
    assert!(std::fs::read(&transcript).unwrap().starts_with(&original));
}
