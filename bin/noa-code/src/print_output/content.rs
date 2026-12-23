use noa_code_core::{Block, Image, Provider, StopReason, TokenUsage};
use serde_json::{Value, json};

pub(super) fn stop_reason(stop: &StopReason) -> Option<&str> {
    match stop {
        StopReason::EndTurn => Some("end_turn"),
        StopReason::ToolUse => Some("tool_use"),
        StopReason::Continue => Some("compaction"),
        StopReason::MaxTokens => Some("max_tokens"),
        StopReason::Refusal(_) => Some("refusal"),
        StopReason::ContextExceeded => Some("model_context_window_exceeded"),
        StopReason::Failed(_) => Some("stop_sequence"),
        StopReason::Other(reason) if noa_code_agent::is_deferred(stop) => Some(reason.as_str()),
        _ => None,
    }
}

pub(crate) fn canonical_tool(name: &str) -> &str {
    match name {
        "bash" => "Bash",
        "read" => "Read",
        "write" => "Write",
        "edit" => "Edit",
        "glob" => "Glob",
        "grep" => "Grep",
        "ask_user" => "AskUserQuestion",
        _ => name,
    }
}

fn image_json(image: &Image) -> Value {
    json!({
        "type": "image",
        "source": {"type": "base64", "media_type": image.media_type(), "data": image.base64()},
    })
}

pub(super) fn content_block(block: &Block) -> Option<Value> {
    Some(match block {
        Block::Text(text) => json!({ "type": "text", "text": text }),
        Block::Image(image) => image_json(image),
        Block::Pdf(pdf) => noa_code_anthropic::pdf_json(pdf),
        Block::ToolCall { id, name, input } => {
            json!({ "type": "tool_use", "id": id, "name": canonical_tool(name), "input": input })
        }
        Block::ToolResult {
            call_id,
            content,
            parts,
            is_error,
        } => {
            let content = noa_code_anthropic::tool_result_content(content, parts);
            json!({ "type": "tool_result", "tool_use_id": call_id, "content": content, "is_error": is_error })
        }
        Block::Opaque {
            provider: Provider::Anthropic,
            raw,
        }
        | Block::AdvisorCall { raw, .. } => raw.clone(),
        Block::Opaque { .. } | Block::ModelContext(_) | Block::AdvisorThinkingBinding(_) => {
            return None;
        }
    })
}

pub(super) fn usage_json(usage: &TokenUsage) -> Value {
    let mut result = json!({
        "input_tokens": usage.input_tokens.unwrap_or_default(),
        "output_tokens": usage.output_tokens.unwrap_or_default(),
        "cache_read_input_tokens": usage.cache_read_input_tokens.unwrap_or_default(),
        "cache_creation_input_tokens": usage.cache_write_input_tokens.unwrap_or_default(),
    });
    if usage.fast {
        result["speed"] = json!("fast");
    }
    if let Some(geo) = usage.inference_geo {
        result["inference_geo"] = json!(geo.as_str());
    }
    result
}
