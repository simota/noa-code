use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use noa_code_core::{Block, InferenceGeo, Message, Role, StopReason, TokenUsage, valid_mcp_name};
use serde_json::Value;

use super::{SessionConfig, field, invalid, normalize_session_name};
use crate::{PromptCacheInputs, RecordedUsage, RequestActivity, RequestExtensions};

pub(super) fn apply_directory_change(config: &mut SessionConfig, change: &Value) -> io::Result<()> {
    let cwd = Path::new(field(change, "cwd")?);
    if !cwd.is_absolute() {
        return Err(invalid("working directory must be absolute"));
    }
    config.cwd = cwd.to_owned();
    config.system = field(change, "system")?.into();
    Ok(())
}

pub(super) fn apply_instruction_refresh(
    config: &mut SessionConfig,
    refresh: &Value,
) -> io::Result<std::ops::Range<usize>> {
    let system = field(refresh, "system")?;
    let range = serde_json::from_value::<std::ops::Range<usize>>(refresh["range"].clone())?;
    if system.get(range.clone()).is_none() {
        return Err(invalid("invalid refreshed instruction range"));
    }
    config.system = system.to_owned();
    Ok(range)
}

pub(super) fn decode_context_usage(value: &Value) -> io::Result<TokenUsage> {
    if !value.is_object() {
        return Err(invalid("expected a context usage object"));
    }
    let count = |field: &str| match &value[field] {
        Value::Null => Ok(None),
        value => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| invalid(format!("invalid context usage field {field}"))),
    };
    Ok(TokenUsage {
        input_tokens: count("input_tokens")?,
        output_tokens: count("output_tokens")?,
        web_search_requests: count("web_search_requests")?,
        web_search_pricing: value["web_search_pricing"]
            .as_str()
            .and_then(noa_code_core::WebSearchPricing::parse),
        cache_read_input_tokens: count("cache_read_input_tokens")?,
        cache_write_input_tokens: count("cache_write_input_tokens")?,
        fast: value["speed"] == "fast",
        one_hour_cache_write_input_tokens: count("one_hour_cache_write_input_tokens")?,
        inference_geo: value["inference_geo"]
            .as_str()
            .and_then(InferenceGeo::parse),
        advisor_usage: TokenUsage::decode_advisor_usage(&value["advisor_usage"])
            .ok_or_else(|| invalid("invalid advisor usage"))?,
    })
}

pub(super) fn decode_request_metrics(
    metrics: Option<&Value>,
    tokens: TokenUsage,
) -> io::Result<RecordedUsage> {
    let Some(metrics) = metrics else {
        return Ok(RecordedUsage {
            tokens,
            ..RecordedUsage::default()
        });
    };
    if !metrics.is_object() {
        return Err(invalid("expected a request metrics object"));
    }
    let model = match &metrics["model"] {
        Value::Null => None,
        Value::String(model) => Some(model.clone()),
        _ => return Err(invalid("invalid request model")),
    };
    let api_duration_ms = match &metrics["duration_ms"] {
        Value::Null => None,
        value => Some(
            value
                .as_u64()
                .ok_or_else(|| invalid("invalid request duration"))?,
        ),
    };
    let activity = (!metrics["activity"].is_null())
        .then(|| {
            let activity = &metrics["activity"];
            let id = field(activity, "id")?;
            if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(invalid("invalid request activity ID"));
            }
            let unix_seconds = activity["unix_seconds"]
                .as_u64()
                .ok_or_else(|| invalid("invalid request activity time"))?;
            let mcp_servers = activity["mcp_servers"].as_array().and_then(|names| {
                names
                    .iter()
                    .map(|name| {
                        name.as_str()
                            .filter(|name| valid_mcp_name(name) && !name.contains("__"))
                            .map(str::to_owned)
                    })
                    .collect::<Option<_>>()
            });
            let cache_inputs = activity.get("cache_inputs").and_then(|value| {
                Some(PromptCacheInputs {
                    scope: value["scope"].as_u64()?,
                    tools: value["tools"].as_u64()?,
                    system: value["system"].as_u64()?,
                })
            });
            let extensions = activity.get("extensions").and_then(|value| {
                let names = |key: &str| -> Option<BTreeSet<String>> {
                    value[key]
                        .as_array()?
                        .iter()
                        .map(|name| extension_name(name).map(str::to_owned))
                        .collect()
                };
                Some(Box::new(RequestExtensions {
                    skills: names("skills")?,
                    subagent: extension_name(&value["subagent"]).map(str::to_owned),
                    plugins: names("plugins")?,
                    scheduled_run: extension_name(&value["scheduled_run"]).map(str::to_owned),
                }))
            });
            Ok(RequestActivity {
                id: id.to_ascii_lowercase(),
                unix_seconds,
                mcp_servers,
                cache_inputs,
                extensions,
            })
        })
        .transpose()?;
    Ok(RecordedUsage {
        model,
        tokens,
        api_duration_ms,
        activity,
        effort: metrics["effort"].as_str().map(str::to_owned),
    })
}

pub(super) fn extension_name(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
}

pub(super) fn decode_session_title(record: &Value) -> io::Result<String> {
    let title = record["session_title"]
        .as_str()
        .filter(|_| record.as_object().is_some_and(|fields| fields.len() == 1))
        .ok_or_else(|| invalid("invalid session title"))?;
    normalize_session_name(title)
}

pub(super) fn decode_added_workspace(directory: &Value) -> io::Result<&Path> {
    directory
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| invalid("added working directory must be an absolute UTF-8 path"))
}

pub(super) fn legacy_turn_context(blocks: &[Block], stop: Option<&StopReason>) -> bool {
    if blocks.iter().all(|block| {
        matches!(block, Block::Text(text) if text.starts_with("<task-notification>\n")
            && text.ends_with("\n</task-notification>"))
    }) {
        return true;
    }
    let Some((Block::Text(text), context)) = blocks.split_last() else {
        return false;
    };
    stop == Some(&StopReason::EndTurn)
        && context
            .iter()
            .all(|block| matches!(block, Block::ModelContext(_)))
        && text
            .strip_prefix(crate::VERIFICATION_FEEDBACK)
            .and_then(|body| body.strip_prefix("\n\n"))
            .and_then(|body| serde_json::from_str::<Value>(body).ok())
            .is_some_and(|data| data["is_error"].is_boolean() && data["output"].is_string())
}

pub(super) fn recorded_stop(message: &Message, stop: Option<&StopReason>) -> Option<StopReason> {
    if message.role == Role::User {
        return None;
    }
    let calls = message
        .blocks
        .iter()
        .any(|block| matches!(block, Block::ToolCall { .. }));
    Some(match stop {
        Some(
            stop @ (StopReason::EndTurn
            | StopReason::MaxTokens
            | StopReason::Refusal(_)
            | StopReason::Continue
            | StopReason::ContextExceeded),
        ) => stop.clone(),
        Some(stop @ StopReason::Other(_)) if calls => stop.clone(),
        _ if calls => StopReason::ToolUse,
        _ => StopReason::EndTurn,
    })
}
