use noa_code_agent::ToolResultContext;
use noa_code_core::{Block, Request, Role};
use serde_json::{Value, json};

use super::{Classifier, MAX_HISTORY_BYTES, prefix};

const MAX_TOOL_CONTEXT_BYTES: usize = 12_500;

impl Classifier {
    pub(crate) fn note_request(
        &self,
        request: &Request<'_>,
        summary_indices: &[usize],
        can_compact: bool,
        tool_result_contexts: &[ToolResultContext<'_>],
    ) {
        let history = self.recent_history(request, summary_indices);
        let mut context = self.context.write().expect("classifier context");
        context.can_compact = can_compact;
        context.history = json!({
            "workspace_instructions": prefix(request.system, MAX_HISTORY_BYTES),
            "history": history
        });
        let notes = recent_tool_notes(tool_result_contexts);
        if !notes.is_empty() {
            context.history["tool_result_context"] = json!(notes);
        }
    }

    fn recent_history(&self, request: &Request<'_>, summary_indices: &[usize]) -> Vec<Value> {
        let mut history = Vec::new();
        let mut remaining = MAX_HISTORY_BYTES;
        for (index, message) in request.messages.iter().enumerate().rev() {
            let summary = summary_indices.binary_search(&index).is_ok();
            for block in message.blocks.iter().rev() {
                let item = match (message.role, block) {
                    (Role::User, Block::Text(text)) if summary => {
                        json!({"compacted_history": prefix(text, remaining)})
                    }
                    (Role::User, Block::Text(text)) if self.original_session.is_some() => {
                        json!({"delegated_task": prefix(text, remaining)})
                    }
                    (Role::User, Block::Text(text)) => json!({"user": prefix(text, remaining)}),
                    (Role::Assistant, Block::ToolCall { id, name, input }) => {
                        json!({"tool_use_id":id, "tool":name, "input":prefix(&input.to_string(), remaining)})
                    }
                    (Role::Assistant, Block::Opaque { raw, .. }) if raw["type"] == "compaction" => {
                        let Some(text) = raw["content"].as_str() else {
                            continue;
                        };
                        json!({"compacted_history": prefix(text, remaining)})
                    }
                    _ => continue,
                };
                remaining = remaining.saturating_sub(item.to_string().len());
                history.push(item);
                if remaining == 0 {
                    break;
                }
            }
            if remaining == 0 {
                break;
            }
        }
        history.reverse();
        history
    }
}

fn recent_tool_notes(tool_result_contexts: &[ToolResultContext<'_>]) -> Vec<Value> {
    let mut notes = Vec::new();
    let mut remaining = MAX_TOOL_CONTEXT_BYTES;
    for context in tool_result_contexts.iter().rev() {
        let item = json!({
            "tool_use_id": context.tool_use_id,
            "source": if context.note.live_sdk { "live_sdk" } else { "unverified" },
            "text": context.note.text,
        });
        let bytes = item.to_string().len();
        if bytes > remaining {
            break;
        }
        remaining -= bytes;
        notes.push(item);
    }
    notes.reverse();
    notes
}
