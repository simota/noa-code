use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use noa_code_core::{Block, Message, Role, StopReason, TokenUsage};

use super::{config, message};
use crate::{
    MessageLog, Session,
    session::journal::*,
    session::{ReviewBaseline, TaskInput, write},
};

#[test]
fn existing_recorders_follow_only_successful_transcript_switches() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.jsonl");
    let copy = dir.path().join("copy.jsonl");
    let branch = dir.path().join("branch.jsonl");
    let cfg = config(dir.path());
    let mut journal = SessionJournal::default();
    let early = journal.model_recorder();
    journal.save(&source, &cfg, &[]).unwrap();
    let rename = journal.name_recorder().unwrap();
    let model = journal.model_recorder();
    assert!(journal.save(&source, &cfg, &[]).is_err());
    rename("Original").unwrap();
    let original = fs::read(&source).unwrap();
    journal.save(&copy, &cfg, &[]).unwrap();
    rename("Copy").unwrap();
    model("copy-model", "low").unwrap();
    assert_eq!(fs::read(&source).unwrap(), original);
    assert!(!Session::read(&source).unwrap().in_use);
    assert_eq!(journal.name().as_deref(), Some("Copy"));
    assert!(journal.branch(&source, "Collision").is_err());
    rename("Still on copy").unwrap();
    assert_eq!(journal.name().as_deref(), Some("Still on copy"));
    let copied = fs::read(&copy).unwrap();
    journal.branch(&branch, "Branch").unwrap();
    rename("Updated").unwrap();
    early("branch-model", "high").unwrap();
    assert_eq!(fs::read(&copy).unwrap(), copied);
    let saved = Session::read(&copy).unwrap();
    assert!(!saved.in_use);
    assert_eq!(saved.name.as_deref(), Some("Still on copy"));
    assert_eq!(saved.config.model, "copy-model");
    let saved = Session::read(&branch).unwrap();
    assert!(saved.in_use);
    assert_eq!(saved.name.as_deref(), Some("Updated"));
    assert_eq!(saved.config.model, "branch-model");
    assert_eq!(fs::read(&source).unwrap(), original);
}

#[test]
fn saved_rewinds_preserve_abandoned_turns_and_restore_the_selected_context() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rewound.jsonl");
    let mut journal = SessionJournal::default();
    let mut messages = Vec::new();
    let append_turn = |journal: &mut SessionJournal, messages: &mut Vec<Message>, prompt, reply| {
        let input = message(Role::User, prompt);
        let answer = message(Role::Assistant, reply);
        journal.set_next_task(Some(TaskInput {
            text: prompt.into(),
            findings: None,
            handoff: None,
            checkpoint: None,
            message_uuid: None,
            turn_effort: None,
            invoked_skills: Vec::new(),
        }));
        journal.append(&input, None).unwrap();
        journal
            .record_model_reply(
                &answer,
                &StopReason::EndTurn,
                TokenUsage {
                    input_tokens: Some(42),
                    ..TokenUsage::default()
                },
                None,
            )
            .unwrap();
        messages.extend([input, answer]);
    };
    append_turn(
        &mut journal,
        &mut messages,
        "First prompt",
        "Initial answer",
    );
    journal.compact(2, "Earlier summary".into()).unwrap();
    append_turn(
        &mut journal,
        &mut messages,
        "Second prompt",
        "Second answer",
    );
    journal.compact(4, "Later summary".into()).unwrap();
    append_turn(
        &mut journal,
        &mut messages,
        "Third prompt",
        "Discarded answer",
    );
    journal.rewind(&mut messages, 4).unwrap();
    assert_eq!(journal.compaction().unwrap().summary(), "Later summary");
    append_turn(
        &mut journal,
        &mut messages,
        "Replacement prompt",
        "Replacement answer",
    );
    journal.rewind(&mut messages, 2).unwrap();
    assert_eq!(journal.compaction().unwrap().summary(), "Earlier summary");
    append_turn(&mut journal, &mut messages, "New prompt", "Current answer");
    journal.save(&path, &config(dir.path()), &messages).unwrap();
    drop(journal);

    let prior = fs::read_to_string(&path).unwrap();
    assert!(prior.contains("Discarded answer") && prior.contains("Replacement answer"));
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.messages, messages);
    assert_eq!(saved.task_inputs[1].as_ref().unwrap().text, "New prompt");
    assert_eq!(saved.context.recorded_usage.len(), 5);
    assert!(
        saved
            .context
            .recorded_usage
            .iter()
            .all(|reply| { reply.model.is_none() && reply.tokens.input_tokens == Some(42) })
    );
    assert_eq!(
        saved.context.compaction.unwrap().summary(),
        "Earlier summary"
    );
    let mut detached = crate::SessionSource::open(&path)
        .unwrap()
        .without_persistence();
    let mut detached_history = std::mem::take(&mut detached.messages);
    let mut detached_journal = detached.into_journal();
    detached_journal.rewind(&mut detached_history, 2).unwrap();
    assert_eq!(detached_history, messages[..2]);
    let Storage::Detached { archived, .. } = &detached_journal.storage else {
        panic!("expected detached journal");
    };
    assert_eq!(archived, &messages[2..]);
    assert_eq!(fs::read_to_string(&path).unwrap(), prior);
    let mut journal = Session::open(&path).unwrap().into_journal();
    assert!(journal.rewind(&mut messages, 1).is_err());
    let original = messages.clone();
    journal.rewind(&mut messages, 0).unwrap();
    assert!(messages.is_empty() && journal.compaction().is_none());
    drop(journal);
    assert_eq!(fs::read_to_string(&path).unwrap(), prior);
    assert_eq!(Session::read(&path).unwrap().messages, original);

    let mut journal = Session::open(&path).unwrap().into_journal();
    messages = original;
    journal.rewind(&mut messages, 0).unwrap();
    append_turn(&mut journal, &mut messages, "Fresh prompt", "Fresh answer");
    drop(journal);
    let next = fs::read_to_string(&path).unwrap();
    assert!(next.starts_with(&prior) && next.len() > prior.len());
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.messages, messages);
    assert!(saved.context.compaction.is_none());
    assert_eq!(saved.context.recorded_usage.len(), 6);

    let prompt = next[prior.len()..].lines().next().unwrap();
    let mut torn = prior.into_bytes();
    torn.extend_from_slice(prompt.as_bytes());
    fs::write(&path, torn).unwrap();
    assert_eq!(Session::read(&path).unwrap().messages.len(), 4);

    drop(Session::open(&path).unwrap());
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    write(&mut file, &serde_json::json!({"conversation_rewind": 0})).unwrap();
    assert!(Session::read(&path).unwrap().messages.is_empty());
}

#[test]
fn saving_before_a_prompt_keeps_the_original_history_until_the_pending_rewind_continues() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let copy = dir.path().join("copy.jsonl");
    let config = config(dir.path());
    let original = [
        message(Role::User, "Keep"),
        message(Role::Assistant, "Kept"),
        message(Role::User, "Second"),
        message(Role::Assistant, "Earlier answer"),
        message(Role::User, "Third"),
        message(Role::Assistant, "Later answer"),
    ];
    let mut journal = SessionJournal::default();
    for item in &original {
        let stop = (item.role == Role::Assistant).then_some(StopReason::EndTurn);
        journal.append(item, stop.as_ref()).unwrap();
    }
    let mut messages = original.to_vec();
    journal.rewind(&mut messages, 4).unwrap();
    journal.compact(4, "Temporary summary".into()).unwrap();
    journal.rewind(&mut messages, 2).unwrap();
    assert!(journal.compaction().is_none());
    journal.compact(2, "Kept summary".into()).unwrap();
    journal.save(&path, &config, &messages).unwrap();
    journal.branch(&copy, "Experiment").unwrap();
    let unmodified = Session::read(&copy).unwrap();
    assert_eq!(unmodified.messages, original);
    assert!(unmodified.context.compaction.is_none());
    assert_eq!(unmodified.name.as_deref(), Some("Experiment"));
    let input = message(Role::User, "Continue from here");
    journal.append(&input, None).unwrap();
    messages.push(input);
    let continued = Session::read(&copy).unwrap();
    assert_eq!(continued.messages, messages);
    assert_eq!(
        continued.context.compaction.unwrap().summary(),
        "Kept summary"
    );
    assert_eq!(Session::read(&path).unwrap().messages, original);
}

#[test]
fn a_directory_change_replays_without_losing_history_and_updates_catalog_inspection() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("subproject");
    let path = dir.path().join("moved.jsonl");
    let messages = [
        message(Role::User, "Keep the conversation"),
        message(Role::Assistant, "Original answer"),
    ];
    let mut journal = Session::save(
        &path,
        config(dir.path()),
        &messages,
        Some(&StopReason::EndTurn),
    )
    .unwrap()
    .into_journal();
    let original = fs::read(&path).unwrap();
    journal
        .change_directory(&destination, "new project instructions")
        .unwrap();
    drop(journal);
    assert!(fs::read(&path).unwrap().starts_with(&original));
    let result = Session::read(&path).unwrap();
    assert_eq!(result.messages, messages);
    assert_eq!(result.config.cwd, destination);
    assert_eq!(result.config.system, "new project instructions");
    let inspected = Session::inspect(&path).unwrap();
    assert_eq!(inspected.cwd, result.config.cwd);
    assert_eq!(inspected.system, result.config.system);
}

#[test]
fn branching_switches_the_writer_after_copying_and_naming_the_new_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.jsonl");
    let fork = dir.path().join("fork.jsonl");
    let mut journal = Session::create(&source, config(dir.path()))
        .unwrap()
        .into_journal();
    journal.rename("Original").unwrap();
    journal
        .append(&message(Role::User, "initial task"), None)
        .unwrap();
    journal
        .append(
            &message(Role::Assistant, "initial reply"),
            Some(&StopReason::EndTurn),
        )
        .unwrap();
    journal.complete("initial reply").unwrap();
    let prefix = fs::read(&source).unwrap();

    let collision = journal.branch(&source, "Collision").unwrap_err();
    assert_eq!(collision.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(journal.name().as_deref(), Some("Original"));

    journal.branch(&fork, "Experiment").unwrap();
    assert_eq!(journal.name().as_deref(), Some("Experiment"));
    assert_eq!(
        Session::read(&fork).unwrap().completed_report.as_deref(),
        Some("initial reply")
    );
    journal
        .append(&message(Role::User, "fork task"), None)
        .unwrap();
    assert_eq!(fs::read(&source).unwrap(), prefix);
    assert!(fs::read(&fork).unwrap().starts_with(&prefix));
    let original = Session::read(&source).unwrap();
    let branch = Session::read(&fork).unwrap();
    assert_eq!(original.name.as_deref(), Some("Original"));
    assert_eq!(branch.name.as_deref(), Some("Experiment"));
    assert_eq!(original.messages.len(), 2);
    assert_eq!(branch.messages.len(), 3);
}

#[test]
fn review_baselines_follow_user_text_through_late_save_and_fork() {
    use crate::SessionSource;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let config = config(workspace.path());
    let saved = dir.path().join("saved.jsonl");
    let live = dir.path().join("live.jsonl");
    let fork = dir.path().join("fork.jsonl");
    let baseline = ReviewBaseline {
        tree: "123456789abcdef0".repeat(4),
        untracked: [
            Path::new(OsStr::from_bytes(b"notes-\xff")).to_owned(),
            "untracked".into(),
        ]
        .into(),
    };
    let messages = [
        message(Role::User, "task"),
        Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "call".into(),
                content: "ok".into(),
                parts: Vec::new(),
                is_error: false,
            }],
        },
    ];
    let mut late = SessionJournal::default();
    let mut recording = Session::create(&live, config.clone())
        .unwrap()
        .into_journal();
    for journal in [&mut late, &mut recording] {
        journal.set_review_baseline(Some(baseline.clone()));
        for message in &messages {
            journal.append(message, None).unwrap();
        }
    }
    assert_eq!(late.saved_header().unwrap(), None);
    late.save(&saved, &config, &messages).unwrap();
    let bytes = fs::read(&saved).unwrap();
    let header = bytes.split_inclusive(|&b| b == b'\n').next().unwrap();
    assert_eq!(late.saved_header().unwrap().unwrap(), header);
    drop(late);
    drop(recording);
    assert_eq!(fs::read(&live).unwrap(), fs::read(&saved).unwrap());
    drop(SessionSource::open(&saved).unwrap().fork(&fork).unwrap());
    let renamed = dir.path().join("renamed");
    fs::rename(fork, &renamed).unwrap();
    assert_eq!(fs::read(&renamed).unwrap(), bytes);
    let mut resumed = Session::open(&renamed).unwrap().into_journal();
    assert_eq!(resumed.saved_header().unwrap().unwrap(), header);
    assert_eq!(resumed.review_baseline(), Some(&baseline));
    resumed.set_review_baseline(None);
    resumed
        .append(&message(Role::User, "new task"), None)
        .unwrap();
    drop(resumed);
    assert!(fs::read(&renamed).unwrap().starts_with(&bytes));
    assert_eq!(
        Session::open(&renamed).unwrap().messages.last(),
        Some(&message(Role::User, "new task"))
    );
    assert_eq!(
        Session::open(&renamed)
            .unwrap()
            .into_journal()
            .review_baseline(),
        None
    );
    let source = Session::open(&saved).unwrap();
    assert_eq!(source.messages, messages);
    assert_eq!(source.into_journal().review_baseline(), Some(&baseline));
}

#[test]
fn saving_later_preserves_the_same_records_as_logging_from_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let live_path = dir.path().join("live.jsonl");
    let saved_path = dir.path().join("saved.jsonl");
    let config = config(dir.path());
    let mut live = Session::create(&live_path, config.clone()).unwrap();
    let mut journal = SessionJournal::default();
    let messages = [
        message(Role::User, "start"),
        message(Role::Assistant, "partial response"),
        message(Role::User, "follow up"),
        message(Role::Assistant, "done"),
        message(Role::User, "another task"),
        message(Role::User, "after the interruption"),
    ];
    for (index, (message, stop)) in messages
        .iter()
        .zip([
            None,
            Some(StopReason::MaxTokens),
            None,
            Some(StopReason::EndTurn),
            None,
            None,
        ])
        .enumerate()
    {
        live.append(message, stop.as_ref()).unwrap();
        journal.append(message, stop.as_ref()).unwrap();
        if index == 3 {
            live.complete("done and verified").unwrap();
            journal.complete("done and verified").unwrap();
        }
        if index == 4 {
            live.interrupt().unwrap();
            journal.interrupt().unwrap();
        }
    }
    live.context_exceeded().unwrap();
    journal.context_exceeded().unwrap();

    assert!(!journal.is_saved());
    journal.save(&saved_path, &config, &messages).unwrap();
    assert!(journal.is_saved());
    let saved = Session::read(&saved_path).unwrap();
    assert_eq!(fs::read(&saved_path).unwrap(), fs::read(live_path).unwrap());
    assert_eq!(
        fs::metadata(&saved_path).unwrap().permissions().mode() & 0o077,
        0
    );
    assert_eq!(saved.messages, messages);
    assert_eq!(saved.stop, Some(StopReason::ContextExceeded));
    assert!(saved.completed_report.is_none());
}

#[test]
fn a_rejected_completion_replays_identically_after_an_initial_or_late_save() {
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path());
    let live_path = dir.path().join("live.jsonl");
    let late_path = dir.path().join("late.jsonl");
    let mut live = Session::create(&live_path, config.clone())
        .unwrap()
        .into_journal();
    let mut late = SessionJournal::default();
    let messages = [message(Role::Assistant, "model answer")];
    for journal in [&mut live, &mut late] {
        journal
            .append(&messages[0], Some(&StopReason::EndTurn))
            .unwrap();
        journal.complete("earlier report").unwrap();
        journal
            .reject_completion("review failed", "invalid review")
            .unwrap();
    }
    late.save(&late_path, &config, &messages).unwrap();
    assert_eq!(fs::read(&live_path).unwrap(), fs::read(&late_path).unwrap());
    let saved = Session::read(&live_path).unwrap();
    assert_eq!(saved.messages, messages);
    assert_eq!(saved.stop, Some(StopReason::Other("review failed".into())));
    assert!(saved.completed_report.is_none());
    assert_eq!(saved.rejected_report.as_deref(), Some("invalid review"));
    late.append(&message(Role::User, "follow up"), None)
        .unwrap();
    let next = Session::read(&late_path).unwrap();
    assert!(next.rejected_report.is_none());
    assert!(next.stop.is_none());
}

#[test]
fn a_failed_save_leaves_the_journal_available_for_retry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let config = config(dir.path());
    let mut journal = SessionJournal::default();
    let messages = [message(Role::Assistant, "done")];
    journal
        .append(&messages[0], Some(&StopReason::EndTurn))
        .unwrap();
    journal.complete("verified").unwrap();

    assert!(journal.save(&path, &config, &[]).is_err());
    assert!(!path.exists());
    fs::write(&path, b"existing file").unwrap();
    assert!(journal.save(&path, &config, &messages).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"existing file");
    let retry = dir.path().join("retry.jsonl");
    assert!(!journal.is_saved());
    journal.save(&retry, &config, &messages).unwrap();
    let saved = Session::read(&retry).unwrap();
    assert_eq!(saved.completed_report.as_deref(), Some("verified"));
    assert_eq!(saved.messages, messages);
    assert!(Session::open(&retry).is_err());
    drop(journal);
    assert_eq!(
        Session::open(&retry).unwrap().stop,
        Some(StopReason::EndTurn)
    );
}
