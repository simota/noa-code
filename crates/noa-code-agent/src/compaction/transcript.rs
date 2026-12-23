use std::fmt::Write as _;
use std::ops::Range;

use noa_code_core::{Block, Message, Provider, Role};

use super::{BLOCK_BYTES, ContextCompaction, RECENT_BYTES};

pub(crate) fn can_compact_tool_history(
    messages: &[Message],
    previous: Option<&ContextCompaction>,
    range: &Range<usize>,
) -> bool {
    range.start > 0
        && range.end <= messages.len()
        && !range.is_empty()
        && messages[range.start - 1].has_user_input()
        && previous.is_none_or(|context| {
            !context.contains(range.start - 1) && !context.contains(range.end)
        })
        && messages[range.clone()]
            .iter()
            .enumerate()
            .any(|(offset, message)| {
                previous.is_none_or(|context| !context.contains(range.start + offset))
                    && message
                        .blocks
                        .iter()
                        .any(|block| matches!(block, Block::ToolResult { .. }))
            })
}

pub(crate) fn has_tool_call(message: &Message) -> bool {
    message.role == Role::Assistant
        && message
            .blocks
            .iter()
            .any(|block| matches!(block, Block::ToolCall { .. }))
}

pub(super) fn recovery_range(
    messages: &[Message],
    previous: Option<&ContextCompaction>,
    prompt: Option<usize>,
    end: usize,
) -> Option<Range<usize>> {
    let prompt = prompt?;
    let tool_history = prompt + 1..end;
    if can_compact_tool_history(messages, previous, &tool_history) {
        Some(tool_history)
    } else {
        (prompt > 0
            && previous.is_none_or(|context| {
                !context.contains(prompt) && context.has_new_messages(&(0..prompt))
            }))
        .then_some(0..prompt)
    }
}

pub(super) fn append_visible(
    view: &mut Vec<Message>,
    messages: &[Message],
    range: Range<usize>,
    invalid_thinking_until: usize,
) {
    let split = invalid_thinking_until.clamp(range.start, range.end);
    for message in &messages[range.start..split] {
        let blocks = message
            .blocks
            .iter()
            .filter(|block| {
                !matches!(
                    block,
                    Block::Opaque { provider: Provider::Anthropic, raw }
                        if matches!(raw["type"].as_str(), Some("thinking" | "redacted_thinking"))
                )
            })
            .cloned()
            .collect::<Vec<_>>();
        if !blocks.is_empty() {
            view.push(Message {
                role: message.role,
                blocks,
            });
        }
    }
    view.extend_from_slice(&messages[split..range.end]);
}

pub(super) fn recent_transcript(messages: &[Message]) -> Vec<String> {
    let mut entries = Vec::new();
    let mut remaining = RECENT_BYTES;
    for message in messages.iter().rev() {
        let mut entry = match message.role {
            Role::User => "User:\n".to_owned(),
            Role::Assistant => "Assistant:\n".to_owned(),
        };
        for block in &message.blocks {
            match block {
                Block::Text(text) | Block::ModelContext(text) => {
                    let _ = writeln!(entry, "{}", excerpt(text, BLOCK_BYTES));
                }
                Block::ToolCall { name, input, .. } => {
                    let _ = writeln!(
                        entry,
                        "Tool {name}: {}",
                        excerpt(&input.to_string(), BLOCK_BYTES)
                    );
                }
                Block::ToolResult {
                    content, is_error, ..
                } => {
                    let result = if *is_error { "error" } else { "result" };
                    let _ = writeln!(entry, "Tool {result}: {}", excerpt(content, BLOCK_BYTES));
                }
                Block::Image(image) => {
                    let _ = writeln!(entry, "[Image attachment: {}]", image.media_type());
                }
                Block::Pdf(pdf) => {
                    let _ = writeln!(
                        entry,
                        "[PDF attachment: {}]",
                        excerpt(&pdf.filename, BLOCK_BYTES)
                    );
                }
                Block::Opaque { raw, .. } if raw["type"] == "compaction" => {
                    if let Some(summary) = raw["content"].as_str() {
                        let _ = writeln!(
                            entry,
                            "Earlier provider summary: {}",
                            excerpt(summary, BLOCK_BYTES)
                        );
                    }
                }
                Block::Opaque { .. }
                | Block::AdvisorCall { .. }
                | Block::AdvisorThinkingBinding(_) => {}
            }
            if entry.len() >= remaining {
                break;
            }
        }
        let entry = excerpt(&entry, remaining);
        remaining = remaining.saturating_sub(entry.len());
        entries.push(entry);
        if remaining == 0 {
            break;
        }
    }
    entries.reverse();
    entries
}

pub(super) fn excerpt(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        return text.to_owned();
    }
    text[..text.floor_char_boundary(bytes)].to_owned()
}
