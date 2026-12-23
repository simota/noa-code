use std::fs;
use std::fs::File;

use noa_code_core::file_lock::FileLock;
use noa_code_core::{Block, FileLineChanges, Message, Role, StopReason, ToolOutput};

use super::{config, message};
use crate::{
    MessageLog, RecordedUsage, Session,
    session::journal::*,
    session::tools::{dispatch_record, result_record, results_complete_record},
    session::{message_record, write},
};

#[test]
fn tool_line_totals_are_preserved_in_direct_and_late_saves() {
    let directory = tempfile::tempdir().unwrap();
    let direct = directory.path().join("direct.jsonl");
    let late = directory.path().join("late.jsonl");
    let config = config(directory.path());
    let user = message(Role::User, "Edit the fixture.");
    let assistant = Message {
        role: Role::Assistant,
        blocks: vec![Block::ToolCall {
            id: "edit-1".into(),
            name: "edit".into(),
            input: serde_json::json!({"path":"fixture.txt","old":"before","new":"after"}),
        }],
    };
    let changes = FileLineChanges {
        added: 3,
        removed: 2,
    };
    let output = ToolOutput {
        line_changes: changes,
        ..ToolOutput::ok("updated fixture.txt")
    };
    let results = Message {
        role: Role::User,
        blocks: vec![output.clone().into_block("edit-1".into())],
    };
    let run = |journal: &mut SessionJournal| {
        journal.append(&user, None).unwrap();
        journal.begin_tool_batch(&assistant).unwrap();
        journal.dispatch_tools(&[0]).unwrap();
        journal.record_tool_result(0, &output).unwrap();
        journal.finish_tool_batch(&results).unwrap();
        assert_eq!(journal.context().line_changes, changes);
        assert_eq!(journal.context().turn_line_changes, changes);
    };
    let mut saved = Session::create(&direct, config.clone())
        .unwrap()
        .into_journal();
    run(&mut saved);
    drop(saved);
    let mut unsaved = SessionJournal::default();
    run(&mut unsaved);
    unsaved
        .save(&late, &config, &[user, assistant, results])
        .unwrap();
    drop(unsaved);
    assert_eq!(
        std::fs::read(&direct).unwrap(),
        std::fs::read(&late).unwrap()
    );
    let restored = Session::read(&late).unwrap();
    assert_eq!(restored.context.line_changes, changes);
    assert_eq!(restored.context.turn_line_changes, changes);
}

#[test]
fn a_deferred_call_replays_as_pending_until_dispatch_and_then_recovers_as_unknown() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("deferred.jsonl");
    let prompt = message(Role::User, "review the write first");
    let tool = Message {
        role: Role::Assistant,
        blocks: vec![Block::ToolCall {
            id: "call-1".into(),
            name: "write".into(),
            input: serde_json::json!({"path":"test.txt","content":"test"}),
        }],
    };
    let mut journal = Session::create(&path, config(directory.path()))
        .unwrap()
        .into_journal();
    journal.append(&prompt, None).unwrap();
    journal.begin_tool_batch(&tool).unwrap();
    journal.defer_tool_batch().unwrap();
    journal.defer_tool_batch().unwrap();
    drop(journal);

    let resume = crate::SessionResume::open(&path).unwrap();
    assert_eq!(resume.snapshot().messages, [prompt.clone(), tool.clone()]);
    assert!(
        resume
            .snapshot()
            .stop
            .as_ref()
            .is_some_and(crate::is_deferred)
    );
    let mut journal = resume.activate().unwrap().into_journal();
    journal.dispatch_tools(&[0]).unwrap();
    drop(journal);

    let resume = crate::SessionResume::open(&path).unwrap();
    assert_eq!(resume.snapshot().messages, [prompt, tool]);
    assert_eq!(resume.snapshot().stop, Some(StopReason::ToolUse));
    let mut journal = resume.activate().unwrap().into_journal();
    let output = journal.take_pending_tool_results().unwrap();
    assert_eq!(
        output.blocks,
        [Block::ToolResult {
            call_id: "call-1".into(),
            content: crate::UNKNOWN_TOOL_OUTCOME.into(),
            parts: Vec::new(),
            is_error: true,
        }]
    );
}

#[test]
fn tracked_tool_images_survive_late_save_and_incomplete_batch_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let prompt = message(Role::User, "Look at the fixture.");
    let call = Message {
        role: Role::Assistant,
        blocks: vec![Block::ToolCall {
            id: "image-call".into(),
            name: "read".into(),
            input: serde_json::json!({"path":"fixture.png"}),
        }],
    };
    let mut output = ToolOutput::ok("Image read");
    output.parts = Box::new([noa_code_core::ToolResultPart::Image(
        noa_code_core::Image::from_base64("image/png", "iVBORw0KGgo=").unwrap(),
    )]);
    let result = Message {
        role: Role::User,
        blocks: vec![output.clone().into_block("image-call".into())],
    };
    assert!(!result.has_user_input());

    let mut journal = SessionJournal::default();
    journal.append(&prompt, None).unwrap();
    journal.begin_tool_batch(&call).unwrap();
    journal.dispatch_tools(&[0]).unwrap();
    journal.record_tool_result(0, &output).unwrap();
    journal.finish_tool_batch(&result).unwrap();
    let messages = [prompt, call, result.clone()];
    journal.save(&path, &config(dir.path()), &messages).unwrap();
    drop(journal);
    assert_eq!(Session::read(&path).unwrap().messages, messages);

    let contents = fs::read_to_string(&path).unwrap();
    let incomplete = contents
        .strip_suffix("{\"tool_results_complete\":true}\n")
        .unwrap();
    fs::write(&path, incomplete).unwrap();
    let mut resumed = crate::SessionResume::open(&path)
        .unwrap()
        .activate()
        .unwrap()
        .into_journal();
    assert_eq!(resumed.take_pending_tool_results(), Some(result));
}

#[test]
fn impossible_tool_progress_is_rejected_without_modifying_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let batch = Message {
        role: Role::Assistant,
        blocks: vec![Block::ToolCall {
            id: "read-one".into(),
            name: "read".into(),
            input: serde_json::json!({"path":"one"}),
        }],
    };
    for records in [
        vec![dispatch_record(&[1])],
        vec![dispatch_record(&[0]), dispatch_record(&[0])],
        vec![result_record(0, "before dispatch", false, None, &[], None)],
        vec![
            dispatch_record(&[0]),
            result_record(0, "one", false, None, &[], None),
            result_record(0, "duplicate", true, None, &[], None),
        ],
        vec![results_complete_record(), dispatch_record(&[0])],
        vec![serde_json::json!({"tool_results_complete": false})],
        vec![serde_json::json!({"tool_dispatch": [0], "tool_results_complete": true})],
        vec![message_record(
            &message(Role::User, "premature task"),
            None,
            None,
        )],
    ] {
        let path = dir.path().join("corrupt.jsonl");
        let mut journal = Session::create(&path, config(dir.path()))
            .unwrap()
            .into_journal();
        journal.begin_tool_batch(&batch).unwrap();
        drop(journal);
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        for record in &records {
            write(&mut file, record).unwrap();
        }
        drop(file);
        let before = fs::read(&path).unwrap();
        assert!(Session::read(&path).is_err(), "{records:?}");
        assert!(Session::open(&path).is_err(), "{records:?}");
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_file(&path).unwrap();
    }
}

#[test]
fn a_shared_journal_stops_accepting_appends_after_a_write_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("read-only.jsonl");
    fs::write(&path, b"first record\n").unwrap();
    let file = JournalFile::new(
        FileLock::exclusive(File::open(&path).unwrap()).unwrap(),
        None,
    );
    let recorder = UsageRecorder::new(Some(file.clone()));
    assert!(file.write(&name_record("Second record")).is_err());
    let error = recorder.record(RecordedUsage::default()).unwrap_err();
    assert_eq!(error.to_string(), "session journal write failed previously");
    assert_eq!(fs::read(&path).unwrap(), b"first record\n");
}
