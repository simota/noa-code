use noa_code_core::{Block, Image, Message, Pdf, Role, ToolResultPart};
use serde_json::{Value, json};

fn image_json(image: &Image) -> Value {
    json!({
        "type": "image",
        "source": {"type": "base64", "media_type": image.media_type(), "data": image.base64()},
    })
}

pub fn pdf_json(pdf: &Pdf) -> Value {
    json!({
        "type":"document",
        "title":pdf.filename,
        "source":{"type":"base64","media_type":"application/pdf","data":pdf.base64()},
    })
}

pub fn tool_result_content(text: &str, parts: &[ToolResultPart]) -> Value {
    let mut parts = parts
        .iter()
        .filter_map(|part| match part {
            ToolResultPart::Image(image) => Some(image_json(image)),
            ToolResultPart::Pdf(pdf) => Some(pdf_json(pdf)),
            ToolResultPart::Text(text) => Some(json!({"type":"text","text":text})),
            ToolResultPart::McpServerError
            | ToolResultPart::Warning(_)
            | ToolResultPart::InvokedSkill(_) => None,
        })
        .peekable();
    if parts.peek().is_none() {
        return json!(text);
    }
    let mut blocks = Vec::new();
    if !text.trim().is_empty() {
        blocks.push(json!({"type": "text", "text": text}));
    }
    blocks.extend(parts);
    Value::Array(blocks)
}

pub(crate) fn bounded_tool_use_name(name: &str) -> &str {
    match name.char_indices().nth(200) {
        Some((end, _)) => &name[..end],
        None => name,
    }
}

fn visible_blocks(message: &Message) -> impl Iterator<Item = &Block> {
    message.blocks.iter().filter(|block| match block {
        Block::Text(text) | Block::ModelContext(text) => !text.trim().is_empty(),
        Block::AdvisorThinkingBinding(_) => false,
        _ => true,
    })
}

pub(crate) fn last_cacheable_message_block(messages: &[Message]) -> Option<(usize, usize)> {
    let mut last = None;
    let mut message_index = 0;
    for message in messages {
        let mut nonempty = false;
        for (block_index, block) in visible_blocks(message).enumerate() {
            nonempty = true;
            if matches!(
                block,
                Block::Text(_)
                    | Block::ModelContext(_)
                    | Block::Image(_)
                    | Block::Pdf(_)
                    | Block::ToolCall { .. }
                    | Block::ToolResult { .. }
            ) {
                last = Some((message_index, block_index));
            }
        }
        message_index += usize::from(nonempty);
    }
    last
}

pub(crate) fn message_json(message: &Message) -> Option<Value> {
    let role = match message.role {
        Role::User => "user",
        Role::Assistant => "assistant",
    };
    let content: Vec<Value> = visible_blocks(message)
        .map(|block| match block {
            Block::Text(text) | Block::ModelContext(text) => json!({"type": "text", "text": text}),
            Block::Image(image) => image_json(image),
            Block::Pdf(pdf) => pdf_json(pdf),
            Block::ToolCall { id, name, input } => {
                json!({"type": "tool_use", "id": id, "name": bounded_tool_use_name(name), "input": input})
            }
            Block::ToolResult {
                call_id,
                content,
                parts,
                is_error,
            } => json!({
                    "type": "tool_result",
                    "tool_use_id": call_id,
                    "content": tool_result_content(content, parts),
                    "is_error": is_error,
            }),
            Block::Opaque { raw, .. } => {
                let mut block = raw.clone();
                if block["type"] == "tool_use"
                    && let Some(Value::String(name)) = block.get_mut("name")
                {
                    name.truncate(bounded_tool_use_name(name).len());
                }
                block
            }
            Block::AdvisorCall { raw, .. } => raw.clone(),
            Block::AdvisorThinkingBinding(_) => unreachable!("binding blocks are not rendered"),
        })
        .collect();
    (!content.is_empty()).then(|| json!({"role": role, "content": content}))
}
