use std::fs;

use noa_code_core::{Message, Role, StopReason};

use super::{config, message};
use crate::{
    MessageLog, RecordedUsage, ReplyMetadata, RequestActivity, Session, session::RecalledPrompt,
    session::journal::*,
};

#[test]
fn peer_idle_notices_keep_their_positions_without_adding_model_messages() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("idle-notices.jsonl");
    let user = message(Role::User, "Watch the worker.");
    let assistant = message(Role::Assistant, "The watch is registered.");
    let mut journal = SessionJournal::default();
    journal.append(&user, None).unwrap();
    journal
        .record_peer_idle_notice(1, "First worker is idle.")
        .unwrap();
    journal
        .append(&assistant, Some(&StopReason::EndTurn))
        .unwrap();
    journal
        .record_peer_idle_notice(2, "Second worker is idle.")
        .unwrap();
    let messages = [user, assistant];
    journal
        .save(&path, &config(directory.path()), &messages)
        .unwrap();
    drop(journal);
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.messages, messages);
    assert_eq!(
        saved.context.peer_idle_notices,
        [
            (1, "First worker is idle.".into()),
            (2, "Second worker is idle.".into())
        ]
    );
}

#[test]
fn peer_idle_notice_after_rewind_is_kept_before_the_replacement_prompt() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("rewind-idle-notice.jsonl");
    let mut journal = Session::create(&path, config(directory.path()))
        .unwrap()
        .into_journal();
    let mut messages = vec![message(Role::User, "Original prompt")];
    journal.append(&messages[0], None).unwrap();
    journal
        .record_peer_idle_notice(1, "Notice from the discarded turn.")
        .unwrap();
    journal.rewind(&mut messages, 0).unwrap();
    journal
        .record_peer_idle_notice(0, "Worker is idle.")
        .unwrap();
    let replacement = message(Role::User, "Replacement prompt");
    journal.append(&replacement, None).unwrap();
    drop(journal);
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.messages, [replacement]);
    assert_eq!(
        saved.context.peer_idle_notices,
        [(0, "Worker is idle.".to_owned())]
    );
}

#[test]
fn recalled_prompts_survive_late_save_without_entering_the_conversation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.jsonl");
    let first = message(Role::User, "first sent prompt");
    let second = message(Role::User, "second sent prompt");
    let mut journal = SessionJournal::default();
    let remember = journal.recall_recorder();
    let remember_drafts = journal.recall_draft_recorder();
    let image = RecalledPrompt {
        text: "Check [Image #1]".into(),
        clipboard: Some(crate::RecalledClipboard {
            run: Some("286715fb-4698-41e3-89ff-adede1ab2054".into()),
            offset: 80,
            length: 212,
        }),
    };
    journal.append(&first, None).unwrap();
    remember(&["first recalled draft".into()]).unwrap();
    remember_drafts(std::slice::from_ref(&image)).unwrap();
    journal
        .save(
            &path,
            &config(directory.path()),
            std::slice::from_ref(&first),
        )
        .unwrap();
    journal.append(&second, None).unwrap();
    remember(&[
        "second recalled draft".into(),
        "third recalled draft".into(),
    ])
    .unwrap();
    remember_drafts(std::slice::from_ref(&image)).unwrap();
    drop(journal);

    let reopened = Session::read(&path).unwrap();
    assert!(!reopened.in_use);
    assert_eq!(reopened.messages, [first, second]);
    assert_eq!(
        reopened.context.recalled_prompts,
        [
            (1, vec![String::from("first recalled draft").into()]),
            (1, vec![image.clone()]),
            (
                2,
                vec![
                    String::from("second recalled draft").into(),
                    String::from("third recalled draft").into()
                ]
            ),
            (2, vec![image]),
        ],
    );
}

#[test]
fn reply_metadata_aligns_with_legacy_messages_and_rewinds_after_replay() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("transcript.jsonl");
    let mut messages = vec![
        message(Role::User, "legacy task"),
        message(Role::Assistant, "legacy reply"),
    ];
    let session = Session::save(
        &path,
        config(directory.path()),
        &messages,
        Some(&StopReason::EndTurn),
    )
    .unwrap();
    let mut journal = session.into_journal();
    let append = |journal: &mut SessionJournal, messages: &mut Vec<Message>, label: &str, time| {
        let prompt = message(Role::User, label);
        let reply = message(Role::Assistant, "reply");
        journal.append(&prompt, None).unwrap();
        journal
            .record_metered_reply(
                &reply,
                &StopReason::EndTurn,
                RecordedUsage {
                    model: Some(label.into()),
                    activity: Some(RequestActivity {
                        id: format!("{time:032x}"),
                        unix_seconds: time,
                        mcp_servers: None,
                        cache_inputs: None,
                        extensions: None,
                    }),
                    ..RecordedUsage::default()
                },
                None,
            )
            .unwrap();
        messages.extend([prompt, reply]);
    };
    append(&mut journal, &mut messages, "abandoned", 20);
    journal.rewind(&mut messages, 2).unwrap();
    append(&mut journal, &mut messages, "replacement", 30);
    let expected = [
        ReplyMetadata::default(),
        ReplyMetadata {
            model: Some("replacement".into()),
            unix_seconds: Some(30),
        },
    ];
    assert_eq!(journal.context().replies, expected);
    assert_eq!(journal.recorded_usage().len(), 2);
    drop(journal);

    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.messages, messages);
    assert_eq!(saved.context.replies, expected);
    assert_eq!(saved.context.recorded_usage.len(), 2);
}

#[test]
fn advisor_rejection_survives_a_late_save_and_is_reset_in_a_new_branch() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original.jsonl");
    let branch = dir.path().join("branch.jsonl");
    let mut journal = SessionJournal::default();
    let task = message(Role::User, "task");
    journal.append(&task, None).unwrap();
    journal.record_advisor_pairing_rejection().unwrap();
    journal.record_advisor_pairing_rejection().unwrap();
    journal
        .save(&original, &config(dir.path()), std::slice::from_ref(&task))
        .unwrap();

    let source = fs::read_to_string(&original).unwrap();
    assert_eq!(
        source.matches("\"advisor_pairing_rejected\":true").count(),
        1
    );
    journal.branch(&branch, "Experiment").unwrap();
    assert!(!journal.context().advisor_pairing_rejected);
    drop(journal);

    assert!(
        Session::read(&original)
            .unwrap()
            .context
            .advisor_pairing_rejected
    );
    let saved = Session::read(&branch).unwrap();
    assert!(!saved.context.advisor_pairing_rejected);
    assert_eq!(saved.messages, [task]);
    assert!(fs::read_to_string(&branch).unwrap().starts_with(&source));
}

#[test]
fn a_session_color_survives_late_save_and_can_be_reset_on_a_branch() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original.jsonl");
    let branch = dir.path().join("branch.jsonl");
    let mut journal = SessionJournal::default();
    journal.set_color(Some("pink")).unwrap();
    let task = message(Role::User, "task");
    journal.append(&task, None).unwrap();
    journal
        .save(&original, &config(dir.path()), std::slice::from_ref(&task))
        .unwrap();
    let prefix = fs::read(&original).unwrap();
    journal.branch(&branch, "Experiment").unwrap();
    drop(journal);
    let mut resumed = Session::open(&branch).unwrap().into_journal();
    assert_eq!(resumed.context().color.as_deref(), Some("pink"));
    resumed.set_color(None).unwrap();
    drop(resumed);
    let saved = Session::read(&branch).unwrap();
    assert_eq!(saved.context.color, None);
    assert_eq!(saved.messages, [task]);
    assert!(fs::read(&branch).unwrap().starts_with(&prefix));
    assert_eq!(fs::read(&original).unwrap(), prefix);
    assert_eq!(
        Session::read(&original).unwrap().context.color.as_deref(),
        Some("pink")
    );
}

#[test]
fn renames_are_appended_and_preserve_a_completed_report_on_replay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut journal = SessionJournal::default();
    journal.rename("  Title\u{200b}one\x1b  ").unwrap();
    assert_eq!(journal.name().as_deref(), Some("Title one"));
    let messages = [
        message(Role::User, "task"),
        message(Role::Assistant, "reply"),
    ];
    journal.append(&messages[0], None).unwrap();
    journal
        .append(&messages[1], Some(&StopReason::EndTurn))
        .unwrap();
    journal.complete("report").unwrap();
    journal.save(&path, &config(dir.path()), &messages).unwrap();
    let before = fs::read(&path).unwrap();
    journal.rename("Title two").unwrap();
    drop(journal);
    let after = fs::read(&path).unwrap();
    assert!(after.starts_with(&before));
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.name.as_deref(), Some("Title two"));
    assert_eq!(saved.messages, messages);
    assert_eq!(saved.completed_report.as_deref(), Some("report"));
    let journal = Session::open(&path).unwrap().into_journal();
    assert_eq!(journal.name().as_deref(), Some("Title two"));
}
