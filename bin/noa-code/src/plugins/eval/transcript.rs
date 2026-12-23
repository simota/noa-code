use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::path::Path;

use noa_code_agent::model_wire;
use noa_code_core::{Block, Image, Message, Pdf, Provider, Role, ToolResultPart};
use serde_json::Value;

pub(super) fn read(dir: &Path, path: &str) -> Result<Vec<Value>, String> {
    let relative = super::context::relative_path(path)?;
    if relative.extension().is_none_or(|ext| ext != "jsonl") {
        return Err(format!("A transcript must be a .jsonl file: {path}"));
    }
    let parent = super::subdirectory(
        dir,
        relative.parent().expect("relative transcript parent"),
        false,
    )?;
    let file = parent.join(relative.file_name().expect("relative transcript name"));
    let (source, _) = noa_code_tools::PermissionRules::default()
        .open_workspace_file(dir, &file, &[])
        .map_err(|error| format!("Cannot read transcript {}: {error}", file.display()))?;
    let mut rows = Vec::new();
    for (index, line) in BufReader::new(source).lines().enumerate() {
        let line =
            line.map_err(|error| format!("Cannot read transcript {}: {error}", file.display()))?;
        if !line.trim().is_empty() {
            let row: Value = serde_json::from_str(&line).map_err(|error| {
                format!(
                    "Invalid transcript {} at line {}: {error}",
                    file.display(),
                    index + 1
                )
            })?;
            if !row.is_object() {
                return Err(format!(
                    "Expected a transcript object in {} at line {}",
                    file.display(),
                    index + 1
                ));
            }
            rows.push(row);
        }
    }
    if rows.is_empty() {
        return Err(format!("Empty transcript {}", file.display()));
    }
    Ok(rows)
}

pub(super) fn history(rows: Vec<Value>) -> Result<Vec<Message>, String> {
    let mut history = Vec::new();
    let mut pending = BTreeSet::new();
    for row in rows {
        if row["isSidechain"] == true || row["isMeta"] == true {
            continue;
        }
        let row = row.get("message").unwrap_or(&row);
        let role = match row["role"].as_str() {
            Some("user") => Role::User,
            Some("assistant") => Role::Assistant,
            _ => continue,
        };
        let message = if row.get("blocks").is_some() {
            model_wire::decode_message(row.clone()).map_err(|error| error.to_string())?
        } else {
            let blocks = match &row["content"] {
                Value::String(text) => vec![Block::Text(text.clone())],
                Value::Array(blocks) => blocks
                    .iter()
                    .map(|block| decode(block, role))
                    .collect::<Result<_, _>>()?,
                _ => return Err("A transcript message requires content".into()),
            };
            Message { role, blocks }
        };
        for block in &message.blocks {
            match block {
                Block::ToolCall { id, .. }
                    if role != Role::Assistant || !pending.insert(id.clone()) =>
                {
                    return Err(format!("Unexpected historical tool call {id:?}"));
                }
                Block::ToolResult { call_id, .. }
                    if role != Role::User || !pending.remove(call_id) =>
                {
                    return Err(format!("Unmatched historical tool result {call_id:?}"));
                }
                _ => {}
            }
        }
        if !message.blocks.is_empty() {
            history.push(message);
        }
    }
    if !pending.is_empty() {
        return Err("History has tool calls without matching results".into());
    }
    if history
        .first()
        .is_none_or(|message| message.role != Role::User)
    {
        return Err("History must begin with a user message".into());
    }
    Ok(history)
}

fn decode(block: &Value, role: Role) -> Result<Block, String> {
    Ok(match block["type"].as_str() {
        Some("text") => Block::Text(field(block, "text")?.into()),
        Some("image") => Block::Image(image(block)?),
        Some("document") => Block::Pdf(pdf(block)?),
        Some("tool_use") => Block::ToolCall {
            id: field(block, "id")?.into(),
            name: field(block, "name")?.into(),
            input: block
                .get("input")
                .filter(|input| input.is_object())
                .ok_or("A historical tool call requires object input")?
                .clone(),
        },
        Some("tool_result") => {
            let (content, parts) = result_content(&block["content"])?;
            Block::ToolResult {
                call_id: field(block, "tool_use_id")?.into(),
                content,
                parts,
                is_error: block["is_error"] == true,
            }
        }
        Some(_) if role == Role::Assistant => Block::Opaque {
            provider: Provider::Anthropic,
            raw: block.clone(),
        },
        _ => return Err("Unsupported transcript content block".into()),
    })
}

fn result_content(content: &Value) -> Result<(String, Vec<ToolResultPart>), String> {
    match content {
        Value::Null => Ok((String::new(), Vec::new())),
        Value::String(text) => Ok((text.clone(), Vec::new())),
        Value::Array(blocks) => Ok((
            String::new(),
            blocks
                .iter()
                .map(|block| match block["type"].as_str() {
                    Some("text") => Ok(ToolResultPart::Text(field(block, "text")?.into())),
                    Some("image") => image(block).map(ToolResultPart::Image),
                    Some("document") => pdf(block).map(ToolResultPart::Pdf),
                    _ => Err("Unsupported historical tool result content".into()),
                })
                .collect::<Result<_, _>>()?,
        )),
        _ => Err("Invalid historical tool result content".into()),
    }
}

fn image(block: &Value) -> Result<Image, String> {
    let source = &block["source"];
    Image::from_base64(field(source, "media_type")?, field(source, "data")?)
        .ok_or_else(|| "Invalid historical image".into())
}

fn pdf(block: &Value) -> Result<Pdf, String> {
    let name = block["title"].as_str().unwrap_or("document.pdf");
    Pdf::from_base64(name.into(), field(&block["source"], "data")?)
        .ok_or_else(|| "Invalid historical PDF document".into())
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str, String> {
    value[name]
        .as_str()
        .ok_or_else(|| format!("A transcript block requires {name}"))
}

pub(super) fn excerpt<'a>(rows: impl IntoIterator<Item = &'a str>) -> String {
    let rows: Vec<_> = rows.into_iter().collect();
    let first = rows.len().min(12);
    let last = first.max(rows.len().saturating_sub(12));
    rows[..first]
        .iter()
        .copied()
        .chain((first < last).then_some("…"))
        .chain(rows[last..].iter().copied())
        .map(|row| &row[..row.floor_char_boundary(row.len().min(2_048))])
        .collect::<Vec<_>>()
        .join("\n")
}
