use std::fs;

use noa_code_core::{Role, StopReason};

use super::{config, message};
use crate::{
    MessageLog, Session,
    session::journal::*,
    session::{ScheduledRun, TaskInput},
};

#[test]
fn a_permission_selection_keeps_the_saved_report_and_append_only_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let session = Session::create(&path, config(dir.path())).unwrap();
    let mut journal = session.into_journal();
    let original = [
        message(Role::User, "question"),
        message(Role::Assistant, "answer"),
    ];
    journal.append(&original[0], None).unwrap();
    journal
        .append(&original[1], Some(&StopReason::EndTurn))
        .unwrap();
    journal.complete("answer").unwrap();
    let before = fs::read(&path).unwrap();
    journal.select_permission_mode("plan").unwrap();
    drop(journal);
    assert!(fs::read(&path).unwrap().starts_with(&before));
    let reopened = Session::read(&path).unwrap();
    assert_eq!(reopened.config.permissions, "plan");
    assert_eq!(reopened.completed_report.as_deref(), Some("answer"));
    assert_eq!(reopened.messages, original);
}

#[test]
fn a_deferred_permission_mode_is_saved_only_with_the_next_record() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut journal = Session::create(&path, config(dir.path()))
        .unwrap()
        .into_journal();
    journal
        .append(&message(Role::User, "question"), None)
        .unwrap();
    let saved_mode = Session::read(&path).unwrap().config.permissions;
    let before = fs::read(&path).unwrap();
    journal.defer_permission_mode("plan");
    assert_eq!(journal.permission_mode(), Some("plan"));
    drop(journal);
    assert_eq!(fs::read(&path).unwrap(), before);

    let mut journal = Session::open(&path).unwrap().into_journal();
    assert_eq!(journal.permission_mode(), None);
    journal.defer_permission_mode("plan");
    journal
        .append(&message(Role::User, "follow-up"), None)
        .unwrap();
    drop(journal);
    let reopened = Session::read(&path).unwrap();
    assert_ne!(saved_mode, "plan");
    assert_eq!(reopened.config.permissions, "plan");
    assert_eq!(
        reopened.messages,
        [
            message(Role::User, "question"),
            message(Role::User, "follow-up")
        ]
    );
}

#[test]
fn a_model_selection_preserves_transcript_bytes_and_the_completed_report() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut session = Session::create(&path, config(dir.path()))
        .unwrap()
        .into_journal();
    let original = [
        message(Role::User, "question"),
        message(Role::Assistant, "answer"),
    ];
    session.append(&original[0], None).unwrap();
    session
        .append(&original[1], Some(&StopReason::EndTurn))
        .unwrap();
    session.complete("answer").unwrap();
    let bytes = fs::read(&path).unwrap();
    session.select_model("sonnet", "low").unwrap();
    drop(session);
    assert!(fs::read(&path).unwrap().starts_with(&bytes));
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.config.model, "sonnet");
    assert_eq!(saved.config.effort, "low");
    assert_eq!(saved.messages, original);
    assert_eq!(saved.completed_report.as_deref(), Some("answer"));
}

#[test]
fn working_model_selection_updates_only_the_resumable_effort() {
    for save_before_selection in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut config = config(dir.path());
        let prompt = message(Role::User, "Compare the options. ultrathink");
        let mut journal = SessionJournal::default();
        journal.set_next_task(Some(TaskInput {
            text: "Compare the options. ultrathink".into(),
            findings: None,
            handoff: None,
            checkpoint: None,
            message_uuid: None,
            turn_effort: Some("xhigh".into()),
            invoked_skills: Vec::new(),
        }));
        journal.append(&prompt, None).unwrap();
        journal.pause_turn(2).unwrap();
        if save_before_selection {
            journal
                .save(&path, &config, std::slice::from_ref(&prompt))
                .unwrap();
        }
        journal.working_model_recorder()("mock", "low", Some("medium")).unwrap();
        assert_eq!(journal.turn_effort().as_deref(), Some("medium"));
        config.effort = "low".into();
        if !save_before_selection {
            journal
                .save(&path, &config, std::slice::from_ref(&prompt))
                .unwrap();
        }
        drop(journal);
        let prefix = fs::read(&path).unwrap();
        let saved = Session::read(&path).unwrap();
        assert_eq!(saved.messages.as_slice(), std::slice::from_ref(&prompt));
        assert_eq!(saved.config.effort, "low");
        assert_eq!(saved.context.turn_effort.as_deref(), Some("medium"));
        assert_eq!(saved.context.remaining_model_requests, Some(2));
        assert_eq!(
            saved.task_inputs[0]
                .as_ref()
                .unwrap()
                .turn_effort
                .as_deref(),
            Some("xhigh"),
        );
        let journal = Session::open(&path).unwrap().into_journal();
        journal.working_model_recorder()("mock", "low", None).unwrap();
        assert_eq!(journal.turn_effort(), None);
        drop(journal);
        assert!(fs::read(&path).unwrap().starts_with(&prefix));
        assert_eq!(Session::read(&path).unwrap().context.turn_effort, None);
    }
}

#[test]
fn paused_turn_selection_survives_background_notifications_and_late_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let config = config(dir.path());
    let prompt = message(Role::User, "Compare the options. ultrathink");
    let mut journal = SessionJournal::default();
    let scheduled = ScheduledRun {
        id: "review-run".into(),
        prompt: "Compare the options.".into(),
        cadence: "Self-paced".into(),
        unix_seconds: 100,
    };
    journal.start_scheduled_run(scheduled.clone()).unwrap();
    journal.set_next_task_with_model(
        Some(TaskInput {
            text: "Compare the options. ultrathink".into(),
            findings: None,
            handoff: None,
            checkpoint: None,
            message_uuid: None,
            turn_effort: Some("xhigh".into()),
            invoked_skills: Vec::new(),
        }),
        Some("claude-sonnet-5-5".into()),
    );
    journal.append(&prompt, None).unwrap();
    assert_eq!(journal.turn_model(), Some("claude-sonnet-5-5"));
    journal.working_model_recorder()(&config.model, &config.effort, Some("medium")).unwrap();
    let notification = message(Role::User, "A background task finished.");
    journal
        .append_background_notification(&notification)
        .unwrap();
    assert_eq!(journal.turn_effort().as_deref(), Some("medium"));
    journal.pause_turn(2).unwrap();
    journal
        .save(&path, &config, &[prompt.clone(), notification.clone()])
        .unwrap();
    drop(journal);

    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.config.effort, "high");
    assert_eq!(saved.config.model, config.model);
    assert_eq!(
        saved.context.turn_model.as_deref(),
        Some("claude-sonnet-5-5")
    );
    assert_eq!(saved.stop, Some(StopReason::Continue));
    assert_eq!(saved.context.remaining_model_requests, Some(2));
    assert_eq!(
        saved.context.active_scheduled_run.as_deref(),
        Some("review-run")
    );
    assert_eq!(
        saved.context.scheduled_runs,
        std::slice::from_ref(&scheduled)
    );
    assert_eq!(
        Session::read_usage_with_runs(&path).unwrap().scheduled_runs,
        [scheduled]
    );
    assert_eq!(saved.messages, [prompt.clone(), notification.clone()]);
    assert_eq!(saved.context.turn_effort.as_deref(), Some("medium"));
    assert!(saved.task_inputs[1].is_none());
    assert_eq!(
        saved.task_inputs[0]
            .as_ref()
            .unwrap()
            .turn_effort
            .as_deref(),
        Some("xhigh")
    );

    let followup = message(Role::User, "Follow up");
    let mut journal = Session::open(&path).unwrap().into_journal();
    assert_eq!(journal.turn_model(), Some("claude-sonnet-5-5"));
    journal
        .append_queued_input(&followup, "Follow up".into())
        .unwrap();
    drop(journal);
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.messages, [prompt, notification, followup]);
    assert_eq!(saved.context.remaining_model_requests, None);
    assert_eq!(saved.context.turn_model, None);
    assert_eq!(saved.task_inputs[2].as_ref().unwrap().turn_effort, None);
}
