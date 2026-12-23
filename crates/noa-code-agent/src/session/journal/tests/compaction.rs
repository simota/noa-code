use std::fs;
use std::sync::Arc;

use noa_code_core::{Block, Message, Role, StopReason, TokenUsage};

use super::{config, message};
use crate::{MessageLog, Session, StartHookOutputs, session::journal::*};

#[test]
fn a_compaction_checkpoint_round_trips_without_rewriting_messages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut journal = SessionJournal::default();
    let messages = [
        message(Role::User, "original"),
        message(Role::Assistant, "reply"),
    ];
    journal.append(&messages[0], None).unwrap();
    journal
        .append(&messages[1], Some(&StopReason::EndTurn))
        .unwrap();
    journal.compact(messages.len(), "summary".into()).unwrap();
    journal.save(&path, &config(dir.path()), &messages).unwrap();
    drop(journal);
    let saved = Session::open(&path).unwrap();
    assert_eq!(saved.messages, messages);
    assert_eq!(saved.stop, Some(StopReason::EndTurn));
    assert_eq!(
        saved.completed_report.as_deref(),
        Some(crate::COMPACTED_REPORT)
    );
    let journal = saved.into_journal();
    let boundary = journal.compaction().unwrap();
    assert_eq!(boundary.after(), messages.len());
    assert_eq!(boundary.summary(), "summary");
}

#[test]
fn replay_keeps_the_unsummarized_middle_of_two_partial_compactions() {
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("partial.jsonl");
    let mut journal = SessionJournal::default();
    let messages = [
        message(Role::User, "first"),
        message(Role::Assistant, "first reply"),
        message(Role::User, "middle"),
        message(Role::Assistant, "middle reply"),
        message(Role::User, "last"),
        message(Role::Assistant, "last reply"),
    ];
    for pair in messages.as_chunks::<2>().0 {
        journal.append(&pair[0], None).unwrap();
        journal
            .append(&pair[1], Some(&StopReason::EndTurn))
            .unwrap();
    }
    journal.save(&path, &config(dir.path()), &messages).unwrap();
    drop(journal);
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(
            file,
            "{}\n{}",
            serde_json::json!({"context_compaction":{"start":0,"after":2,"summary":"summary of first"}}),
            serde_json::json!({"context_compaction":{"start":4,"after":6,"summary":"summary of last"}})
        )
        .unwrap();
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.messages, messages);
    let context = saved.context.compaction.unwrap();
    let view = context.project(&saved.messages, Some(dir.path()));
    assert_eq!(view.len(), 4);
    assert!(crate::response_text(&view[0].blocks).contains("summary of first"));
    assert_eq!(&view[1..3], &messages[2..4]);
    assert!(crate::response_text(&view[3].blocks).contains("summary of last"));
}

#[test]
fn summarizing_a_prefix_keeps_new_thinking_and_excludes_old_signatures_from_requests() {
    use noa_code_core::Provider;

    let signed_reply = |text: &str| Message {
        role: Role::Assistant,
        blocks: vec![
            Block::Opaque {
                provider: Provider::Anthropic,
                raw: serde_json::json!({"type":"thinking","signature":text}),
            },
            Block::Text(text.into()),
        ],
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("signed.jsonl");
    let mut journal = SessionJournal::default();
    let messages = [
        message(Role::User, "first"),
        message(Role::Assistant, "first reply"),
        message(Role::User, "second"),
        signed_reply("retained answer"),
        message(Role::User, "later"),
        signed_reply("new answer"),
    ];
    for pair in messages[..4].as_chunks::<2>().0 {
        journal.append(&pair[0], None).unwrap();
        journal
            .append(&pair[1], Some(&StopReason::EndTurn))
            .unwrap();
    }
    journal
        .summarize(&messages[..4], 0..2, "first summary".into())
        .unwrap();
    journal.append(&messages[4], None).unwrap();
    journal
        .append(&messages[5], Some(&StopReason::EndTurn))
        .unwrap();
    journal.save(&path, &config(dir.path()), &messages).unwrap();
    drop(journal);
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.messages, messages);
    let context = saved.context.compaction.unwrap();
    let view = context.project(&saved.messages, None);
    assert_eq!(view[2].blocks, [Block::Text("retained answer".into())]);
    assert_eq!(&view[3..], &messages[4..]);
}

#[test]
fn session_start_hook_outputs_follow_rewind_and_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut journal = SessionJournal::default();
    let first = Arc::new(StartHookOutputs::from([(7, 11)]));
    let updated = Arc::new(StartHookOutputs::from([(7, 13)]));
    let with_context = |prompt, context| Message {
        role: Role::User,
        blocks: vec![Block::ModelContext(context), Block::Text(prompt)],
    };
    let mut messages = Vec::new();
    for (prompt, note, outputs) in [
        ("Start.", "initial context", first.clone()),
        ("Continue.", "updated context", updated.clone()),
    ] {
        let prompt = with_context(prompt.into(), note.into());
        journal
            .append_with_start_hook_outputs(&prompt, None, outputs)
            .unwrap();
        messages.push(prompt);
        let reply = message(Role::Assistant, "Done.");
        journal.append(&reply, Some(&StopReason::EndTurn)).unwrap();
        messages.push(reply);
    }
    journal.save(&path, &config(dir.path()), &messages).unwrap();
    drop(journal);
    let session = Session::open(&path).unwrap();
    let mut journal = session.into_journal();
    assert_eq!(journal.context().start_hook_outputs, updated);

    journal.rewind(&mut messages, 2).unwrap();
    assert_eq!(journal.context().start_hook_outputs, first);
    let prompt = message(Role::User, "Replacement prompt.");
    journal.append(&prompt, None).unwrap();
    messages.push(prompt);
    let reply = message(Role::Assistant, "Done again.");
    journal.append(&reply, Some(&StopReason::EndTurn)).unwrap();
    messages.push(reply);
    assert_eq!(
        Session::read(&path).unwrap().context.start_hook_outputs,
        first
    );

    journal
        .compact(messages.len(), "A short summary.".into())
        .unwrap();
    assert!(journal.context().start_hook_outputs.is_empty());
    assert!(
        Session::read(&path)
            .unwrap()
            .context
            .start_hook_outputs
            .is_empty()
    );
}

#[test]
fn recorded_usage_survives_save_and_resume_until_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut journal = SessionJournal::default();
    let messages = [
        message(Role::User, "task"),
        message(Role::Assistant, "reply"),
    ];
    journal.append(&messages[0], None).unwrap();
    journal
        .append(&messages[1], Some(&StopReason::EndTurn))
        .unwrap();
    journal.complete("reply").unwrap();
    let usage = TokenUsage {
        input_tokens: Some(100),
        output_tokens: Some(25),
        cache_read_input_tokens: Some(50),
        ..TokenUsage::default()
    };
    journal.record_context_usage(usage.clone()).unwrap();
    journal.save(&path, &config(dir.path()), &messages).unwrap();
    drop(journal);

    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.messages, messages);
    assert_eq!(saved.completed_report.as_deref(), Some("reply"));
    assert_eq!(saved.context.usage.as_ref(), Some(&usage));
    let mut journal = Session::open(&path).unwrap().into_journal();
    assert_eq!(journal.context().usage.as_ref(), Some(&usage));
    journal
        .compact(messages.len(), "earlier discussion".into())
        .unwrap();
    assert!(journal.context().usage.is_none());
    drop(journal);
    assert!(Session::read(&path).unwrap().context.usage.is_none());
}

#[test]
fn transcript_local_gc_trims_pre_compaction_history_and_preserves_projected_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gc.jsonl");
    let cfg = config(dir.path());
    let mut journal = SessionJournal::default();
    let large_text = "x".repeat(4096);
    let mut messages = Vec::new();
    for _ in 0..8 {
        let user = message(Role::User, &large_text);
        journal.append(&user, None).unwrap();
        messages.push(user);
        let assistant = message(Role::Assistant, &large_text);
        journal
            .append(&assistant, Some(&StopReason::EndTurn))
            .unwrap();
        messages.push(assistant);
    }
    journal
        .compact(messages.len(), "Concise summary of earlier turns.".into())
        .unwrap();
    let post_user = message(Role::User, "Follow-up question");
    journal.append(&post_user, None).unwrap();
    messages.push(post_user);
    let post_assistant = message(Role::Assistant, "Follow-up answer");
    journal
        .append(&post_assistant, Some(&StopReason::EndTurn))
        .unwrap();
    messages.push(post_assistant);
    journal.save(&path, &cfg, &messages).unwrap();

    let before_projection = journal
        .compaction()
        .unwrap()
        .project(&messages, None)
        .into_owned();
    let before_size = fs::metadata(&path).unwrap().len();
    assert!(!journal.local_gc(before_size + 1024).unwrap());
    assert_eq!(fs::metadata(&path).unwrap().len(), before_size);

    assert!(journal.local_gc(1024).unwrap());
    let after_size = fs::metadata(&path).unwrap().len();
    assert!(
        after_size < before_size / 2,
        "{after_size} vs {before_size}"
    );
    assert!(!journal.local_gc(1024).unwrap());
    drop(journal);

    let restored = Session::read(&path).unwrap();
    let after_projection = restored
        .context
        .compaction
        .as_ref()
        .unwrap()
        .project(&restored.messages, None)
        .into_owned();
    assert_eq!(after_projection, before_projection);
}
