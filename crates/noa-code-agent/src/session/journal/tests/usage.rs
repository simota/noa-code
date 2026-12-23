use std::fs;

use noa_code_core::{Role, StopReason, TokenUsage};
use serde_json::Value;

use super::{config, message};
use crate::{MessageLog, RecordedUsage, Session, session::TaskInput, session::journal::*};

#[test]
fn concurrent_usage_follows_a_save_and_late_replies_follow_the_live_branch() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original.jsonl");
    let saved = dir.path().join("saved.jsonl");
    let branch = dir.path().join("branch.jsonl");
    let config = config(dir.path());
    let mut journal = SessionJournal::default();
    let recorder = journal.usage_recorder();
    let usage = |tokens| RecordedUsage {
        model: Some("claude-opus-5-5".into()),
        tokens: TokenUsage {
            input_tokens: Some(tokens),
            cache_write_input_tokens: Some(1),
            one_hour_cache_write_input_tokens: Some(1),
            inference_geo: match tokens {
                1 => Some(noa_code_core::InferenceGeo::Global),
                2 | 4 => Some(noa_code_core::InferenceGeo::Us),
                _ => None,
            },
            fast: true,
            ..TokenUsage::default()
        },
        api_duration_ms: Some(1),
        activity: None,
        effort: None,
    };
    recorder.record(usage(1)).unwrap();
    journal.save(&original, &config, &[]).unwrap();
    journal.save(&saved, &config, &[]).unwrap();
    recorder.record(usage(2)).unwrap();
    let prefix = fs::read(&saved).unwrap();
    journal.branch(&branch, "Branch").unwrap();
    recorder.record(usage(3)).unwrap();
    journal.usage_recorder().record(usage(4)).unwrap();
    assert_eq!(
        *journal.recorded_usage(),
        [usage(1), usage(2), usage(3), usage(4)]
    );
    drop(recorder);
    drop(journal);
    assert_eq!(
        Session::read(&original).unwrap().context.recorded_usage,
        [usage(1)]
    );
    assert_eq!(
        Session::read(&saved).unwrap().context.recorded_usage,
        [usage(1), usage(2)]
    );
    assert_eq!(fs::read(&saved).unwrap(), prefix);
    assert_eq!(
        Session::read(&branch).unwrap().context.recorded_usage,
        [usage(1), usage(2), usage(3), usage(4)]
    );
}

#[test]
fn background_usage_and_parent_records_share_a_complete_journal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut journal = Session::create(&path, config(dir.path()))
        .unwrap()
        .into_journal();
    let recorder = journal.usage_recorder();
    let usage = RecordedUsage {
        api_duration_ms: Some(1),
        tokens: TokenUsage {
            web_search_requests: Some(3),
            web_search_pricing: Some(noa_code_core::WebSearchPricing::VertexAi),
            ..TokenUsage::default()
        },
        ..RecordedUsage::default()
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..16 {
                recorder.record(usage.clone()).unwrap();
            }
        });
        for change in 0..16 {
            journal.rename(&format!("Title {change}")).unwrap();
        }
    });
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.name.as_deref(), Some("Title 15"));
    assert_eq!(Session::read_usage(&path).unwrap(), vec![usage.clone(); 16]);
    assert_eq!(saved.context.recorded_usage, vec![usage; 16]);
}

#[test]
fn background_notifications_use_their_turn_boundary_in_current_and_legacy_journals() {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    for starts_new_turn in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let config = config(dir.path());
        let mut journal = Session::create(&path, config.clone())
            .unwrap()
            .into_journal();
        journal.set_next_task_with_model(
            Some(TaskInput {
                text: "/fixture".into(),
                findings: None,
                handoff: None,
                checkpoint: None,
                message_uuid: None,
                turn_effort: Some("high".into()),
                invoked_skills: Vec::new(),
            }),
            Some("claude-sonnet-5-5".into()),
        );
        journal
            .append(&message(Role::User, "/fixture"), None)
            .unwrap();
        journal.working_model_recorder()(&config.model, &config.effort, Some("medium")).unwrap();
        if starts_new_turn {
            journal
                .append(
                    &message(Role::Assistant, "Done."),
                    Some(&StopReason::EndTurn),
                )
                .unwrap();
            journal.complete("Done.").unwrap();
            journal.reset_turn_selection().unwrap();
        }
        let notification = message(
            Role::User,
            "<task-notification>\nA background task finished.\n</task-notification>",
        );
        journal
            .append_background_notification(&notification)
            .unwrap();
        let expected_model = (!starts_new_turn).then_some("claude-sonnet-5-5");
        let expected_effort = (!starts_new_turn).then_some("medium");
        assert_eq!(journal.turn_model(), expected_model);
        assert_eq!(journal.turn_effort().as_deref(), expected_effort);
        drop(journal);

        let current = Session::read(&path).unwrap();
        assert_eq!(current.context.turn_model.as_deref(), expected_model);
        assert_eq!(current.context.turn_effort.as_deref(), expected_effort);
        assert_eq!(current.messages.last(), Some(&notification));
        let mut legacy = String::new();
        for line in fs::read_to_string(&path).unwrap().lines() {
            let mut record: Value = serde_json::from_str(line).unwrap();
            if record["turn_selection_reset"] == true {
                continue;
            }
            record.as_object_mut().unwrap().remove("turn_context");
            legacy.push_str(&record.to_string());
            legacy.push('\n');
        }
        let legacy_path = dir.path().join("legacy.jsonl");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&legacy_path)
            .unwrap();
        file.write_all(legacy.as_bytes()).unwrap();
        drop(file);
        let restored = Session::read(&legacy_path).unwrap();
        assert_eq!(restored.context.turn_model.as_deref(), expected_model);
        assert_eq!(restored.context.turn_effort.as_deref(), expected_effort);
        assert_eq!(restored.messages, current.messages);
    }
}

#[test]
fn standalone_request_usage_is_saved_even_while_a_rewind_is_pending() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut journal = SessionJournal::default();
    let original = vec![
        message(Role::User, "first task"),
        message(Role::Assistant, "first answer"),
        message(Role::User, "second task"),
        message(Role::Assistant, "second answer"),
    ];
    for entry in &original {
        journal
            .append(
                entry,
                (entry.role == Role::Assistant).then_some(&StopReason::EndTurn),
            )
            .unwrap();
    }
    let context_usage = TokenUsage {
        input_tokens: Some(900),
        ..TokenUsage::default()
    };
    journal.record_context_usage(context_usage.clone()).unwrap();
    let mut history = original.clone();
    journal.rewind(&mut history, 2).unwrap();
    let usage = RecordedUsage {
        model: Some("claude-sonnet-5-5".into()),
        tokens: TokenUsage {
            input_tokens: Some(100),
            output_tokens: Some(10),
            ..TokenUsage::default()
        },
        api_duration_ms: Some(80),
        activity: None,
        effort: Some("xhigh".into()),
    };
    journal.record_request_usage(usage.clone()).unwrap();
    journal
        .compact(history.len(), "first answer summarized".into())
        .unwrap();
    journal.save(&path, &config(dir.path()), &history).unwrap();
    drop(journal);

    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.messages, original);
    assert_eq!(saved.context.usage, Some(context_usage));
    assert_eq!(saved.context.recorded_usage, [usage]);
    assert!(saved.context.compaction.is_none());
}
