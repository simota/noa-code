use std::fs;

use noa_code_core::{Block, Message, PlanUpdate, Role, StopReason, ToolOutput};

use super::{config, message};
use crate::{ContextCompaction, MessageLog, Session, session::journal::*};

#[test]
fn saving_a_plan_approval_preserves_the_unfinished_implementation_context() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut journal = SessionJournal::default();
    let mut config = config(dir.path());
    config.permissions = "plan".into();
    let original = [
        message(Role::User, "planning task"),
        Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "approval".into(),
                name: "ExitPlanMode".into(),
                input: serde_json::json!({}),
            }],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "approval".into(),
                content: "approved".into(),
                parts: Vec::new(),
                is_error: false,
            }],
        },
    ];
    journal.append(&original[0], None).unwrap();
    journal.begin_tool_batch(&original[1]).unwrap();
    journal.dispatch_tools(&[0]).unwrap();
    journal
        .record_tool_result(0, &ToolOutput::ok("approved"))
        .unwrap();
    let context = ContextCompaction::from_approved_plan(3, "Implementation steps".into()).unwrap();
    journal
        .finish_tool_batch_with_approval(&original[2], &context, "acceptEdits")
        .unwrap();
    journal.save(&path, &config, &original).unwrap();
    drop(journal);

    let resumed = Session::read(&path).unwrap();
    assert_eq!(resumed.messages, original);
    assert_eq!(resumed.config.permissions, "acceptEdits");
    assert_eq!(
        resumed.context.approved_plan.as_deref(),
        Some("Implementation steps")
    );
    assert_eq!(resumed.stop, None);
    assert!(resumed.completed_report.is_none());
    let context = resumed.context.compaction.unwrap();
    let model_messages = context.project(&resumed.messages, Some(dir.path()));
    assert_eq!(model_messages.len(), 1);
    let plan = crate::response_text(&model_messages[0].blocks);
    assert!(plan.contains("The user approved the following plan"));
    assert!(plan.ends_with("Implementation steps"));
}

#[test]
fn replay_recovers_legacy_plan_approvals_from_the_confirmed_draft() {
    use noa_code_core::ApprovedPlan;

    for use_legacy_result in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("approved.jsonl");
        let mut config = config(dir.path());
        config.permissions = "plan".into();
        let mut journal = Session::create(&path, config).unwrap().into_journal();
        let answer = Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "exit".into(),
                name: "ExitPlanMode".into(),
                input: serde_json::json!({}),
            }],
        };
        journal
            .append(&message(Role::User, "Plan the work"), None)
            .unwrap();
        journal.begin_tool_batch(&answer).unwrap();
        journal.dispatch_tools(&[0]).unwrap();
        journal
            .record_plan_draft("Confirmed implementation steps.")
            .unwrap();
        let output = ToolOutput {
            plan_update: Some(Box::new(if use_legacy_result {
                PlanUpdate::Mode("default".into())
            } else {
                PlanUpdate::Approved(Box::new(ApprovedPlan {
                    text: "Confirmed implementation steps.".into(),
                    permission_mode: "default".into(),
                }))
            })),
            ..ToolOutput::ok(
                "The user approved this plan. Continue in default mode and implement the approved plan.\n\nConfirmed implementation steps.",
            )
        };
        journal.record_tool_result(0, &output).unwrap();
        let results = Message {
            role: Role::User,
            blocks: vec![output.into_block("exit".into())],
        };
        journal.finish_tool_batch(&results).unwrap();
        let resumed = Session::read(&path).unwrap();
        assert_eq!(
            resumed.context.approved_plan.as_deref(),
            Some("Confirmed implementation steps.")
        );
        assert!(resumed.context.plan_draft.is_none());
        assert_eq!(resumed.config.permissions, "default");
        journal.select_permission_mode("plan").unwrap();
        assert!(
            Session::read(&path)
                .unwrap()
                .context
                .approved_plan
                .is_none()
        );
    }
}

#[test]
fn edits_checkpointed_during_plan_review_are_available_before_the_user_answers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut config = config(dir.path());
    config.permissions = "plan".into();
    let mut journal = Session::create(&path, config).unwrap().into_journal();
    journal
        .append(&message(Role::User, "plan task"), None)
        .unwrap();
    journal
        .begin_tool_batch(&Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "approval".into(),
                name: "ExitPlanMode".into(),
                input: serde_json::json!({}),
            }],
        })
        .unwrap();
    journal.dispatch_tools(&[0]).unwrap();
    let before = fs::read(&path).unwrap();
    journal.record_plan_draft("Edited before approval").unwrap();
    drop(journal);

    assert!(fs::read(&path).unwrap().starts_with(&before));
    let saved = Session::read(&path).unwrap();
    assert_eq!(
        saved.context.plan_draft.as_deref(),
        Some("Edited before approval")
    );
    assert_eq!(saved.config.permissions, "plan");
    assert_eq!(saved.stop, Some(StopReason::ToolUse));
}

#[test]
fn a_successful_plan_edit_is_recoverable_before_the_tool_batch_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let mut journal = Session::create(&path, config(dir.path()))
        .unwrap()
        .into_journal();
    journal
        .append(&message(Role::User, "investigate"), None)
        .unwrap();
    journal
        .begin_tool_batch(&Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "draft".into(),
                name: "write".into(),
                input: serde_json::json!({"path":"/tmp/old-plan.md","content":"Draft to preserve"}),
            }],
        })
        .unwrap();
    journal.dispatch_tools(&[0]).unwrap();
    let before = fs::read(&path).unwrap();
    journal
        .record_tool_result(
            0,
            &ToolOutput {
                plan_update: Some(Box::new(PlanUpdate::Draft("Draft to preserve".into()))),
                ..ToolOutput::ok("updated plan.md")
            },
        )
        .unwrap();
    drop(journal);

    assert!(fs::read(&path).unwrap().starts_with(&before));
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.config.permissions, "plan");
    assert_eq!(
        saved.context.plan_draft.as_deref(),
        Some("Draft to preserve")
    );
    assert_eq!(saved.stop, Some(StopReason::ToolUse));
}
