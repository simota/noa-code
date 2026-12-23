use std::io;

use noa_code_core::{
    AdvisorThinkingBinding, Block, Image, InvokedSkillBody, Message, Pdf, Provider, Role,
    StopReason, ToolResultPart,
};
use serde_json::{Value, json};

pub fn encode_message(message: &Message) -> Value {
    let role = match message.role {
        Role::User => "user",
        Role::Assistant => "assistant",
    };
    let blocks = message
        .blocks
        .iter()
        .map(|block| match block {
            Block::Text(text) => json!({"type":"text", "text":text}),
            Block::ModelContext(text) => json!({"type":"model_context", "text":text}),
            Block::Image(image) => {
                encode_image(image)
            }
            Block::Pdf(pdf) => encode_pdf(pdf),
            Block::ToolCall { id, name, input } => {
                json!({"type":"call", "id":id, "name":name, "input":input})
            }
            Block::ToolResult {
                call_id,
                content,
                parts,
                is_error,
            } => {
                let mut result = json!({"type":"result", "call_id":call_id, "content":content, "error":is_error});
                encode_parts(&mut result, parts);
                result
            }
            Block::Opaque { provider, raw } => json!({"type":"opaque", "provider": match provider {
            Provider::Anthropic => "anthropic", Provider::OpenAi => "openai",
        }, "raw":raw}),
            Block::AdvisorCall { raw, model } => {
                json!({"type":"advisor_call", "raw":raw, "model":model})
            }
            Block::AdvisorThinkingBinding(binding) => {
                json!({"type":"advisor_thinking_binding", "model":binding.model,
                    "drop_mismatched":binding.drop_mismatched})
            }
        })
        .collect::<Vec<_>>();
    json!({"role":role,"blocks":blocks})
}

pub fn decode_message(mut value: Value) -> io::Result<Message> {
    let role = match field(&value, "role")? {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        _ => return Err(invalid("invalid session message role")),
    };
    let blocks = value
        .get_mut("blocks")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("missing session message blocks"))?
        .iter_mut()
        .map(|block| {
            Ok(match field(block, "type")? {
                "text" => Block::Text(take_field(block, "text")?),
                "model_context" if role == Role::User => {
                    Block::ModelContext(take_field(block, "text")?)
                }
                "image" if role == Role::User => Block::Image(decode_image(block)?),
                "pdf" if role == Role::User => Block::Pdf(decode_pdf(block)?),
                "call" => Block::ToolCall {
                    id: take_field(block, "id")?,
                    name: take_field(block, "name")?,
                    input: block["input"].take(),
                },
                "result" => Block::ToolResult {
                    call_id: take_field(block, "call_id")?,
                    content: take_field(block, "content")?,
                    parts: decode_parts(block)?,
                    is_error: block["error"]
                        .as_bool()
                        .ok_or_else(|| invalid("missing session tool result status"))?,
                },
                "opaque" => Block::Opaque {
                    provider: match field(block, "provider")? {
                        "anthropic" => Provider::Anthropic,
                        "openai" => Provider::OpenAi,
                        _ => return Err(invalid("invalid session block provider")),
                    },
                    raw: block["raw"].take(),
                },
                "advisor_call" if role == Role::Assistant => Block::AdvisorCall {
                    raw: block["raw"].take(),
                    model: take_field(block, "model")?,
                },
                "advisor_thinking_binding" if role == Role::Assistant => {
                    Block::AdvisorThinkingBinding(AdvisorThinkingBinding {
                        model: block["model"].as_str().map(str::to_owned),
                        drop_mismatched: block["drop_mismatched"]
                            .as_bool()
                            .ok_or_else(|| invalid("missing advisor thinking binding status"))?,
                    })
                }
                _ => return Err(invalid("invalid session block type")),
            })
        })
        .collect::<io::Result<_>>()?;
    Ok(Message { role, blocks })
}

fn encode_image(image: &Image) -> Value {
    json!({"type":"image", "media_type":image.media_type(), "data":image.base64()})
}

fn decode_image(value: &Value) -> io::Result<Image> {
    Image::from_base64(field(value, "media_type")?, field(value, "data")?)
        .ok_or_else(|| invalid("invalid session image"))
}

fn encode_pdf(pdf: &Pdf) -> Value {
    json!({"type":"pdf","filename":pdf.filename,"data":pdf.base64()})
}

fn decode_pdf(value: &Value) -> io::Result<Pdf> {
    Pdf::from_base64(field(value, "filename")?.to_owned(), field(value, "data")?)
        .ok_or_else(|| invalid("invalid session PDF"))
}

pub(super) fn encode_invoked_skill(skill: &InvokedSkillBody) -> Value {
    json!({"name":skill.name,"body":skill.body})
}

pub(super) fn decode_invoked_skill(value: &Value) -> io::Result<InvokedSkillBody> {
    Ok(InvokedSkillBody::new(
        field(value, "name")?,
        field(value, "body")?,
    ))
}

pub(super) fn encode_parts(result: &mut Value, parts: &[ToolResultPart]) {
    let warnings: Vec<_> = parts.iter().filter_map(ToolResultPart::warning).collect();
    if !warnings.is_empty() {
        result["warnings"] = json!(warnings);
    }
    let parts: Vec<_> = parts
        .iter()
        .filter_map(|part| match part {
            ToolResultPart::Image(image) => Some(encode_image(image)),
            ToolResultPart::Pdf(pdf) => Some(encode_pdf(pdf)),
            ToolResultPart::Text(text) => Some(json!({"type":"text","text":text})),
            ToolResultPart::InvokedSkill(skill) => {
                result["invoked_skill"] = encode_invoked_skill(skill);
                None
            }
            ToolResultPart::Warning(_) => None,
            ToolResultPart::McpServerError => {
                result["mcp_server_error"] = Value::Bool(true);
                None
            }
        })
        .collect();
    if !parts.is_empty() {
        result["parts"] = parts.into();
    }
}

pub(super) fn decode_parts(result: &Value) -> io::Result<Vec<ToolResultPart>> {
    let mut parts = match result.get("parts") {
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|part| match field(part, "type")? {
                "image" => decode_image(part).map(ToolResultPart::Image),
                "pdf" => decode_pdf(part).map(ToolResultPart::Pdf),
                "text" => Ok(ToolResultPart::Text(field(part, "text")?.to_owned())),
                _ => Err(invalid("invalid session tool result part")),
            })
            .collect(),
        None => match result.get("images") {
            None => Ok(Vec::new()),
            Some(Value::Array(images)) => images
                .iter()
                .map(|image| decode_image(image).map(ToolResultPart::Image))
                .collect(),
            _ => Err(invalid("invalid session tool result images")),
        },
        _ => Err(invalid("invalid session tool result parts")),
    }?;
    if result["mcp_server_error"] == true {
        parts.push(ToolResultPart::McpServerError);
    }
    if let Some(skill) = result.get("invoked_skill") {
        parts.push(ToolResultPart::InvokedSkill(decode_invoked_skill(skill)?));
    }
    if let Some(warnings) = result.get("warnings") {
        let warnings = warnings
            .as_array()
            .ok_or_else(|| invalid("invalid session tool result warnings"))?;
        for warning in warnings {
            let warning = warning
                .as_str()
                .ok_or_else(|| invalid("invalid session tool result warning"))?;
            parts.push(ToolResultPart::Warning(warning.to_owned()));
        }
    }
    Ok(parts)
}

pub fn encode_stop(stop: &StopReason) -> Value {
    json!(match stop {
        StopReason::Interrupted => "interrupted",
        StopReason::EndTurn => "end_turn",
        StopReason::ToolUse => "tool_use",
        StopReason::Continue => "continue",
        StopReason::MaxTokens => "max_tokens",
        StopReason::Refusal(_) => "refusal",
        StopReason::ContextExceeded => "context_exceeded",
        StopReason::Failed(message) => return json!({"failed":message}),
        StopReason::Other(message) => return json!({"other":message}),
    })
}

pub fn decode_stop(value: &Value) -> io::Result<Option<StopReason>> {
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(match value.as_str() {
        Some("interrupted") => StopReason::Interrupted,
        Some("end_turn") => StopReason::EndTurn,
        Some("tool_use") => StopReason::ToolUse,
        Some("continue") => StopReason::Continue,
        Some("max_tokens") => StopReason::MaxTokens,
        Some("refusal") => StopReason::Refusal(None),
        Some("context_exceeded") => StopReason::ContextExceeded,
        None if value.get("failed").is_some() => StopReason::Failed(field(value, "failed")?.into()),
        None if value.is_object() => StopReason::Other(field(value, "other")?.into()),
        _ => return Err(invalid("invalid session stop reason")),
    }))
}

pub(super) fn field<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| invalid(format!("invalid session field {key}")))
}

pub(super) fn take_field(value: &mut Value, key: &str) -> io::Result<String> {
    match value.get_mut(key) {
        Some(Value::String(text)) => Ok(std::mem::take(text)),
        _ => Err(invalid(format!("invalid session field {key}"))),
    }
}

pub(super) fn invalid(error: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.into())
}
