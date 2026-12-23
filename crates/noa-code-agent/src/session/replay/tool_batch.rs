use std::io::{self};
use std::sync::Arc;

use noa_code_core::{Block, FileLineChanges, MAX_PLAN_BYTES, StopReason};
use serde_json::Value;

use super::ReplayState;
use crate::{
    ClassifierContextNote, ContextCompaction, MAX_CLASSIFIER_CONTEXT_CHARS,
    session::{invalid, take_field},
};

impl ReplayState {
    pub(super) fn tool_progress(&mut self, record: &mut Value) -> io::Result<()> {
        let batch = self.pending_tools.as_mut().expect("pending tool batch");
        if record.as_object().is_none_or(|fields| fields.len() != 1) {
            return Err(invalid("expected one session tool progress record"));
        }
        if let Some(indices) = record.get("tool_dispatch") {
            batch.dispatch(indices)?;
            self.stop = Some(StopReason::ToolUse);
        } else if record["tool_deferred"] == true {
            batch.defer()?;
            self.stop = Some(StopReason::Other(crate::TOOL_DEFERRED.into()));
        } else if let Some(result) = record.get_mut("tool_result") {
            if let Some(update) = batch.finish(result, self.context.plan_draft.as_deref())?
                && let Some(mode) = self.context.apply_plan_update(&update)
            {
                self.config.permissions = mode;
            }
            if let Some(changes) = result.get("line_changes") {
                let changes = FileLineChanges {
                    added: changes["added"]
                        .as_u64()
                        .ok_or_else(|| invalid("invalid lines added"))?,
                    removed: changes["removed"]
                        .as_u64()
                        .ok_or_else(|| invalid("invalid lines removed"))?,
                };
                self.context.line_changes.accumulate(changes);
                self.context.turn_line_changes.accumulate(changes);
            }
            if result["error"] == false
                && let Some(text) = result["classifier_context"]
                    .as_str()
                    .filter(|text| !text.trim().is_empty())
            {
                let index = usize::try_from(
                    result["index"]
                        .as_u64()
                        .expect("validated tool result index"),
                )
                .expect("validated tool result index");
                self.context.classifier_contexts.insert(
                    (self.messages.len(), index),
                    ClassifierContextNote {
                        text: text.chars().take(MAX_CLASSIFIER_CONTEXT_CHARS).collect(),
                        live_sdk: false,
                    },
                );
            }
        } else if let Some(draft) = record.get("plan_draft") {
            let draft = draft
                .as_str()
                .filter(|draft| draft.len() <= MAX_PLAN_BYTES)
                .ok_or_else(|| invalid("invalid plan draft checkpoint"))?;
            self.context.plan_draft = Some(draft.to_owned());
            self.context.approved_plan = None;
            self.config.permissions = "plan".into();
        } else if record["tool_results_complete"] == true {
            self.messages
                .push(self.pending_tools.take().unwrap().into_results());
            self.stop = None;
        } else if record["conversation_ended"] == true {
            let is_end_call = self.messages.last().is_some_and(|message| {
                message
                    .blocks
                    .iter()
                    .filter_map(|block| match block {
                        Block::ToolCall { name, .. } => Some(name.as_str()),
                        _ => None,
                    })
                    .eq([crate::EndConversation::NAME])
            });
            let results = self.pending_tools.take().unwrap().into_results();
            if !is_end_call
                || !matches!(
                    results.blocks.as_slice(),
                    [Block::ToolResult {
                        is_error: false,
                        ..
                    }]
                )
            {
                return Err(invalid(
                    "conversation end requires one successful EndConversation call",
                ));
            }
            self.messages.push(results);
            self.stop = Some(crate::end_conversation::stop());
        } else if let Some(approval) = record.get_mut("plan_approval") {
            let after = self.messages.len() + 1;
            if approval["after"].as_u64() != Some(after as u64) {
                return Err(invalid("invalid approved plan context boundary"));
            }
            let results = self.pending_tools.take().unwrap().into_results();
            if !matches!(
                results.blocks.as_slice(),
                [Block::ToolResult {
                    is_error: false,
                    ..
                }]
            ) {
                return Err(invalid("plan approval requires one successful tool result"));
            }
            let plan = take_field(approval, "plan")?;
            self.config.permissions = take_field(approval, "permission_mode")?;
            self.context.approve_plan(&plan);
            self.context.compaction = Some(ContextCompaction::from_approved_plan(after, plan)?);
            self.context.prompt_cache.awaiting_rebuild = true;
            self.context.start_hook_outputs = Arc::default();
            self.context.usage = None;
            self.messages.push(results);
            self.stop = None;
        } else {
            return Err(invalid("unexpected record in session tool batch"));
        }
        Ok(())
    }
}
