use std::collections::HashSet;

use noa_code_core::{Block, MAX_RETAINED_SKILL_BYTES, Message, Role, ToolResultPart};

use super::{ContextCompaction, MAX_RETAINED_SKILLS_BYTES, RESTORED_CONTEXT, excerpt};
use crate::{TaskInput, has_compaction_summary};

pub(super) fn needs_restored_context(
    messages: &[Message],
    compaction: Option<&ContextCompaction>,
) -> bool {
    let local = compaction.and_then(|compaction| {
        compaction
            .summaries
            .iter()
            .max_by_key(|summary| summary.partial_history_end.unwrap_or(summary.range.end))
    });
    let last_reply = messages
        .iter()
        .rposition(|message| message.role == Role::Assistant);
    let after = local.map(|summary| summary.partial_history_end.unwrap_or(summary.range.end));
    let after = match (after, last_reply) {
        (Some(after), last) if last.is_none_or(|index| index < after) => {
            (local.is_some_and(|summary| !summary.approved_plan)).then_some(after)
        }
        (_, Some(index)) if has_compaction_summary(&messages[index]) => Some(index + 1),
        _ => None,
    };
    after.and_then(|after| messages.get(after..)).is_some_and(|retained| {
        !retained.iter().flat_map(|message| &message.blocks).any(
            |block| matches!(block, Block::ModelContext(text) if text.starts_with(RESTORED_CONTEXT)),
        )
    })
}

pub(super) fn restored_skills(
    messages: &[Message],
    inputs: &[Option<TaskInput>],
    compaction: Option<&ContextCompaction>,
) -> Vec<String> {
    let native_boundary = messages
        .iter()
        .rposition(has_compaction_summary)
        .unwrap_or(0);
    let mut inputs = inputs.iter();
    let mut invocations = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if message.has_user_input()
            && let Some(Some(task)) = inputs.next()
        {
            invocations.extend(task.invoked_skills.iter().map(|skill| (index, skill)));
        }
        for block in &message.blocks {
            if let Block::ToolResult {
                parts,
                is_error: false,
                ..
            } = block
            {
                invocations.extend(parts.iter().filter_map(|part| match part {
                    ToolResultPart::InvokedSkill(skill) => Some((index, skill)),
                    _ => None,
                }));
            }
        }
    }
    let mut seen = HashSet::new();
    let mut remaining = MAX_RETAINED_SKILLS_BYTES;
    let mut restored = Vec::new();
    for (index, skill) in invocations.into_iter().rev() {
        if !seen.insert(skill.name.as_str())
            || (index >= native_boundary
                && !compaction.is_some_and(|context| context.contains(index)))
        {
            continue;
        }
        let body = excerpt(&skill.body, MAX_RETAINED_SKILL_BYTES);
        let Some(budget) = remaining.checked_sub(body.len()) else {
            break;
        };
        remaining = budget;
        restored.push(format!("Skill {:?}\n{body}", skill.name));
    }
    restored.reverse();
    restored
}
