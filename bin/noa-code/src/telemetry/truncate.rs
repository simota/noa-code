use serde_json::{Map, Value};

pub(crate) const DEFAULT_CONTENT_MAX_LENGTH: usize = 61_440;
const TOOL_INPUT_VALUE_MAX_CHARS: usize = 512;
const TOOL_INPUT_TOTAL_MAX_UTF16: usize = 4_096;
const TOOL_INPUT_MAX_DEPTH: usize = 6;
const TOOL_INPUT_MAX_COLLECTION: usize = 20;

pub(crate) fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

pub(crate) fn truncate_utf16(text: &str, max_utf16: usize) -> (String, bool, usize) {
    let original = utf16_len(text);
    if original <= max_utf16 {
        return (text.to_owned(), false, original);
    }
    if max_utf16 == 0 {
        return (String::new(), true, original);
    }
    let marker = format!("... [TRUNCATED {original} chars]");
    let marker_len = utf16_len(&marker);
    if marker_len >= max_utf16 {
        return (take_utf16(&marker, max_utf16), true, original);
    }
    let prefix = take_utf16(text, max_utf16 - marker_len);
    let mut out = String::with_capacity(prefix.len() + marker.len());
    out.push_str(&prefix);
    out.push_str(&marker);
    (out, true, original)
}

pub(crate) fn take_utf16(text: &str, max_utf16: usize) -> String {
    let mut count = 0usize;
    let mut end = 0usize;
    for (idx, ch) in text.char_indices() {
        let width = ch.len_utf16();
        if count + width > max_utf16 {
            break;
        }
        count += width;
        end = idx + ch.len_utf8();
    }
    text[..end].to_owned()
}

pub(crate) fn truncate_tool_input(input: &Value, tool_name: &str, log_responses: bool) -> String {
    let sanitized = sanitize_tool_value(input, 0, tool_name, log_responses);
    let serialized = serde_json::to_string(&sanitized).unwrap_or_default();
    let (bounded, _, _) = truncate_utf16(&serialized, TOOL_INPUT_TOTAL_MAX_UTF16);
    bounded
}

fn sanitize_tool_value(value: &Value, depth: usize, tool_name: &str, log_responses: bool) -> Value {
    if depth >= TOOL_INPUT_MAX_DEPTH {
        return Value::String("[TRUNCATED]".into());
    }
    match value {
        Value::String(text) => {
            if text.chars().count() > TOOL_INPUT_VALUE_MAX_CHARS {
                let (cut, _, _) = truncate_utf16(text, TOOL_INPUT_VALUE_MAX_CHARS);
                Value::String(cut)
            } else {
                Value::String(text.clone())
            }
        }
        Value::Array(items) => {
            let mut out: Vec<Value> = items
                .iter()
                .take(TOOL_INPUT_MAX_COLLECTION)
                .map(|item| sanitize_tool_value(item, depth + 1, tool_name, log_responses))
                .collect();
            if items.len() > TOOL_INPUT_MAX_COLLECTION {
                out.push(Value::String(format!(
                    "[TRUNCATED {} more items]",
                    items.len() - TOOL_INPUT_MAX_COLLECTION
                )));
            }
            Value::Array(out)
        }
        Value::Object(map) => {
            let mut out = Map::new();
            let hide_message = depth == 0
                && !log_responses
                && matches!(
                    tool_name,
                    "SendUserMessage" | "mcp__cowork__send_user_message"
                );
            for (index, (key, entry)) in map.iter().enumerate() {
                if index >= TOOL_INPUT_MAX_COLLECTION {
                    out.insert(
                        "_truncated_keys".into(),
                        Value::Number((map.len() - TOOL_INPUT_MAX_COLLECTION).into()),
                    );
                    break;
                }
                if hide_message
                    && key == "message"
                    && let Some(text) = entry.as_str()
                {
                    out.insert(
                        key.clone(),
                        Value::String(format!("<{} chars; not recorded>", text.chars().count())),
                    );
                    continue;
                }
                out.insert(
                    key.clone(),
                    sanitize_tool_value(entry, depth + 1, tool_name, log_responses),
                );
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}
