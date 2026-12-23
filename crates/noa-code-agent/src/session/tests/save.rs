use std::io;
use std::os::unix::fs::PermissionsExt;

use noa_code_core::{Block, Message, Provider, Role, StopReason};
use serde_json::json;

use super::{config, text};
use crate::MessageLog;
use crate::session::*;

#[test]
fn saving_a_conversation_round_trips_messages_and_resumable_state() {
    let dir = tempfile::tempdir().unwrap();
    let opaque = Block::Opaque {
        provider: Provider::Anthropic,
        raw: json!({"type":"thinking","signature":"kept"}),
    };
    let messages = [
        text(Role::User, "first task"),
        Message {
            role: Role::Assistant,
            blocks: vec![
                opaque,
                Block::ToolCall {
                    id: "c1".into(),
                    name: "read".into(),
                    input: json!({"path":"a.rs"}),
                },
            ],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "c1".into(),
                content: "fn main() {}".into(),
                parts: Vec::new(),
                is_error: false,
            }],
        },
        text(Role::Assistant, "done"),
    ];
    let cases = [
        (
            Some(StopReason::EndTurn),
            &messages[..],
            Some(StopReason::EndTurn),
        ),
        (
            Some(StopReason::Refusal(None)),
            &messages[..],
            Some(StopReason::Refusal(None)),
        ),
        (
            Some(StopReason::Other(
                "required verification did not pass".into(),
            )),
            &messages[..],
            Some(StopReason::EndTurn),
        ),
        (
            Some(StopReason::ToolUse),
            &messages[..2],
            Some(StopReason::ToolUse),
        ),
        (
            Some(StopReason::Interrupted),
            &messages[..3],
            Some(StopReason::Interrupted),
        ),
        (
            Some(StopReason::Interrupted),
            &messages[..2],
            Some(StopReason::ToolUse),
        ),
        (
            Some(StopReason::Failed("HTTP 529".into())),
            &messages[..3],
            None,
        ),
        (
            Some(StopReason::ContextExceeded),
            &messages[..3],
            Some(StopReason::ContextExceeded),
        ),
        (
            Some(StopReason::ContextExceeded),
            &messages[..],
            Some(StopReason::ContextExceeded),
        ),
        (None, &messages[..0], None),
    ];
    for (index, (stop, history, reopened)) in cases.into_iter().enumerate() {
        let path = dir.path().join(format!("saved-{index}.jsonl"));
        let saved = Session::save(&path, config(dir.path()), history, stop.as_ref()).unwrap();
        let in_memory = (saved.messages.clone(), saved.stop.clone());
        drop(saved);
        let session = Session::open(&path).unwrap();
        assert_eq!(in_memory.0, session.messages, "case {index}");
        assert_eq!(in_memory.1, session.stop, "case {index}");
        assert_eq!(session.messages, history, "case {index}");
        assert_eq!(session.stop, reopened, "case {index}");
        assert_eq!(session.config.permissions, "workspace-write");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
            0
        );
    }
}

#[test]
fn a_session_that_cannot_be_created_leaves_no_file() {
    use std::os::unix::ffi::OsStrExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad-cwd.jsonl");
    let mut bad = config(dir.path());
    bad.cwd = std::ffi::OsStr::from_bytes(b"/tmp/\xff").into();
    let error = Session::create(&path, bad).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(!path.exists());
    assert!(Session::create(&path, config(dir.path())).is_ok());
}

#[test]
fn saving_never_replaces_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("existing.jsonl");
    std::fs::write(&path, "keep").unwrap();
    let error = Session::save(&path, config(dir.path()), &[], None)
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep");
}

#[test]
fn a_saved_copy_keeps_an_unusual_stop_after_tool_calls() {
    let dir = tempfile::tempdir().unwrap();
    let messages = [
        text(Role::User, "task"),
        Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "c".into(),
                name: "read".into(),
                input: json!({}),
            }],
        },
    ];
    for (name, stop) in [
        ("other", StopReason::Other("missing stop_reason".into())),
        ("end", StopReason::EndTurn),
    ] {
        let path = dir.path().join(name);
        let mut saved = Session::save(&path, config(dir.path()), &messages, Some(&stop)).unwrap();
        if stop == StopReason::EndTurn {
            saved.complete("done").unwrap();
        }
        drop(saved);
        let reopened = Session::open(&path).unwrap();
        assert_eq!(reopened.messages, messages);
        assert_eq!(reopened.stop, Some(stop));
    }
}

type Case<'a> = (
    &'a [Message],
    Option<StopReason>,
    &'a [Option<&'a StopReason>],
    bool,
    bool,
);

#[test]
fn a_saved_copy_is_byte_identical_to_the_same_turns_recorded_live() {
    let dir = tempfile::tempdir().unwrap();
    let call = Message {
        role: Role::Assistant,
        blocks: vec![
            Block::Opaque {
                provider: Provider::Anthropic,
                raw: json!({"type":"thinking","thinking":"日本\n\"q\"","signature":"s"}),
            },
            Block::ToolCall {
                id: "c1".into(),
                name: "read".into(),
                input: json!({"path":"a.rs","nested":{"n":[1,2.5,null]}}),
            },
        ],
    };
    let result = Message {
        role: Role::User,
        blocks: vec![Block::ToolResult {
            call_id: "c1".into(),
            content: "line\n".repeat(5_000),
            parts: Vec::new(),
            is_error: true,
        }],
    };
    let messages = [
        text(Role::User, "task"),
        call,
        result,
        text(Role::Assistant, "done"),
    ];
    let tool_use = StopReason::ToolUse;
    let end_turn = StopReason::EndTurn;
    let exceeded = StopReason::ContextExceeded;
    let cases: [Case; 4] = [
        (
            &messages,
            Some(StopReason::EndTurn),
            &[None, Some(&tool_use), None, Some(&end_turn)],
            false,
            false,
        ),
        (
            &messages[..3],
            Some(StopReason::Interrupted),
            &[None, Some(&tool_use), None],
            true,
            false,
        ),
        (
            &messages[..3],
            Some(StopReason::ContextExceeded),
            &[None, Some(&tool_use), None],
            false,
            true,
        ),
        (
            &messages,
            Some(StopReason::ContextExceeded),
            &[None, Some(&tool_use), None, Some(&exceeded)],
            false,
            false,
        ),
    ];
    for (index, (history, stop, stops, interrupted, exceeded)) in cases.into_iter().enumerate() {
        let live_path = dir.path().join(format!("live-{index}.jsonl"));
        let mut live = Session::create(&live_path, config(dir.path())).unwrap();
        for (message, stop) in history.iter().zip(stops) {
            live.append(message, *stop).unwrap();
        }
        if interrupted {
            live.interrupt().unwrap();
        }
        if exceeded {
            live.context_exceeded().unwrap();
        }
        drop(live);
        let saved_path = dir.path().join(format!("saved-{index}.jsonl"));
        drop(Session::save(&saved_path, config(dir.path()), history, stop.as_ref()).unwrap());
        assert_eq!(
            std::fs::read(&saved_path).unwrap(),
            std::fs::read(&live_path).unwrap(),
            "case {index}"
        );
    }
}
