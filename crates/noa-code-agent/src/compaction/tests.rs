use noa_code_core::{Block, MAX_RETAINED_SKILL_BYTES, Message, Role};

use super::*;

#[test]
fn restored_skill_bodies_keep_the_latest_versions_within_both_budgets() {
    let mut messages = Vec::new();
    for name in ["oldest", "repeat", "one", "two", "three", "four", "repeat"] {
        let prefix = format!("{name} invocation {}\n", messages.len());
        let output = noa_code_core::ToolOutput::ok(format!(
            "{prefix}{}oversized tail",
            "x".repeat(MAX_RETAINED_SKILL_BYTES),
        ))
        .with_invoked_skill(name);
        messages.push(Message {
            role: Role::User,
            blocks: vec![output.into_block(format!("skill-{}", messages.len()))],
        });
    }
    let compaction = ContextCompaction::replace(
        None,
        ContextSummary::new(0..messages.len(), "Summary".into(), None).unwrap(),
    );
    let restored = restored_skills(&messages, &[], Some(&compaction));
    assert_eq!(restored.len(), 5);
    assert!(restored[0].contains("one invocation 2"));
    assert!(restored[4].contains("repeat invocation 6"));
    assert!(
        restored
            .iter()
            .all(|entry| !entry.contains("oversized tail"))
    );
    assert_eq!(
        restored
            .iter()
            .map(|entry| entry.split_once('\n').unwrap().1.len())
            .sum::<usize>(),
        MAX_RETAINED_SKILLS_BYTES,
    );
}

#[test]
fn file_restoration_follows_the_compaction_event_and_skips_plan_reset() {
    let mut messages = vec![
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Request".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Reply".into())],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Next request".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Working".into())],
        },
    ];
    let summary = ContextSummary::new(0..2, "Summary".into(), Some(4))
        .unwrap()
        .mark_automatic();
    let compaction = ContextCompaction::replace(None, summary);
    assert!(needs_restored_context(&messages, Some(&compaction)));
    messages.push(Message {
        role: Role::User,
        blocks: vec![Block::ModelContext(format!("{RESTORED_CONTEXT}Files"))],
    });
    assert!(!needs_restored_context(&messages, Some(&compaction)));

    let reset = ContextCompaction::from_approved_plan(messages.len(), "Approved".into()).unwrap();
    assert!(!needs_restored_context(&messages, Some(&reset)));
}
