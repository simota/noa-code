use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use noa_code_core::{
    AdvisorPairing, AdvisorThinkingBinding, Block, Message, ModelError, Provider, Role,
};
use serde_json::Value;

use crate::{CloudGateway, CloudGatewayProtocol, strip_extended_context_suffix};

pub(crate) const BETA: &str = "advisor-tool-2026-03-01";
pub(crate) const TOOL_TYPE: &str = "advisor_20260301";
pub(crate) const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

pub enum AdvisorResult<'a> {
    Reviewed(Option<&'a str>),
    Declined(Option<&'a str>),
    Unavailable(Option<&'a str>),
}

pub fn advisor_result(raw: &Value) -> Option<AdvisorResult<'_>> {
    if raw["type"] != "advisor_tool_result" {
        return None;
    }
    let content = &raw["content"];
    let text = content["text"]
        .as_str()
        .filter(|text| !text.trim().is_empty());
    let refused = content["stop_reason"] == "refusal";
    Some(match content["type"].as_str()? {
        "advisor_result" if refused || text.is_none() => AdvisorResult::Declined(text),
        "advisor_result" => AdvisorResult::Reviewed(text),
        "advisor_redacted_result" if refused => AdvisorResult::Declined(None),
        "advisor_redacted_result" => AdvisorResult::Reviewed(None),
        "advisor_tool_result_error" => AdvisorResult::Unavailable(content["error_code"].as_str()),
        _ => return None,
    })
}

#[derive(Clone, Default)]
pub struct AdvisorAvailability(Arc<Availability>);

#[derive(Default)]
struct Availability {
    endpoints: Arc<Mutex<BTreeSet<String>>>,
    pairing: AdvisorPairing,
}

impl AdvisorAvailability {
    pub(crate) fn allowed(&self, endpoint: &str) -> bool {
        !self
            .0
            .endpoints
            .lock()
            .expect("advisor availability")
            .contains(endpoint)
    }

    pub(crate) fn reject(&self, endpoint: &str) {
        self.0
            .endpoints
            .lock()
            .expect("advisor availability")
            .insert(endpoint.into());
    }

    pub fn new_conversation(&self) -> Self {
        Self(Arc::new(Availability {
            endpoints: self.0.endpoints.clone(),
            pairing: AdvisorPairing::default(),
        }))
    }

    pub fn pairing(&self) -> &AdvisorPairing {
        &self.0.pairing
    }

    pub fn pairing_state(&self) -> (u64, bool) {
        self.pairing().state()
    }

    pub fn pairing_rejected(&self) -> bool {
        self.pairing().rejected()
    }

    pub fn restore_pairing_rejection(&self) {
        self.pairing().restore_rejection();
    }

    pub fn reset_pairing(&self) {
        self.pairing().reset();
    }

    pub fn reject_pairing(&self, generation: u64) {
        self.pairing().reject(generation);
    }
}

pub(crate) enum Rejection {
    Type,
    Beta,
    Pairing,
}

pub(crate) fn rejected(error: &ModelError, request: &Value) -> Option<Rejection> {
    let ModelError::Http { status, body, .. } = error else {
        return None;
    };
    if !matches!(status, 400 | 422) {
        return None;
    }
    let envelope: Value = serde_json::from_str(body).ok()?;
    let message = envelope["error"]["message"]
        .as_str()
        .or_else(|| envelope["message"].as_str())?;
    if message.contains("Input tag 'advisor_20260301'")
        || message.contains("Input tag \"advisor_20260301\"")
    {
        return Some(Rejection::Type);
    }
    if message.contains("capability_rejected: beta_header: advisor-tool-2026-03-01")
        || (message.starts_with("Unexpected value(s)")
            && message.contains("anthropic-beta")
            && message.contains(BETA))
    {
        return Some(Rejection::Beta);
    }
    if *status != 400 || envelope["error"]["type"] != "invalid_request_error" {
        return None;
    }
    let advisor = definition(request)?;
    let names_model = |model: &Value| {
        model.as_str().is_some_and(|model| {
            message
                .split(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')))
                .any(|word| word.trim_end_matches('.').eq_ignore_ascii_case(model))
        })
    };
    if !names_model(&advisor["model"]) || !names_model(&request["model"]) {
        return None;
    }
    let message = message.to_ascii_lowercase();
    (message.contains("advisor")
        && [
            "cannot advise",
            "incompatible",
            "not compatible",
            "unsupported",
            "not supported",
            "does not support",
            "invalid pairing",
            "at least as capable",
        ]
        .iter()
        .any(|phrase| message.contains(phrase)))
    .then_some(Rejection::Pairing)
}

pub fn advisor_rank(model: &str) -> Option<u8> {
    let base = strip_extended_context_suffix(model).unwrap_or(model);
    let model = base
        .rsplit_once('-')
        .filter(|(_, date)| date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit()))
        .map_or(base, |(model, _)| model);
    Some(match model {
        "claude-haiku-4-5" => 0,
        "claude-sonnet-4-6" => 1,
        "claude-opus-4-6" => 2,
        "claude-haiku-5-5" | "claude-sonnet-5" => 3,
        "claude-opus-4-7" | "claude-opus-4-8" => 4,
        "claude-sonnet-5-5" => 5,
        "claude-opus-5" | "claude-opus-5-5" => 6,
        "claude-fable-5" | "claude-mythos-5" => 7,
        "claude-fable-5-1" | "claude-mythos-5-1" => 8,
        "claude-fable-5-2" | "claude-mythos-5-2" => 9,
        _ => return None,
    })
}

pub fn supports_advisor_gateway(gateway: Option<&CloudGateway>) -> bool {
    matches!(
        gateway.map(CloudGateway::protocol),
        None | Some(
            CloudGatewayProtocol::ClaudeAws { .. } | CloudGatewayProtocol::ClaudeGoogleCloud { .. }
        )
    )
}

pub(crate) fn is_advisor_call(block: &Value) -> bool {
    block["type"] == "server_tool_use" && block["name"] == "advisor"
}

pub(crate) fn history_blocks(body: &Value) -> impl Iterator<Item = &Value> {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["role"] == "assistant")
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
}

pub(crate) fn beta_needed(body: &Value) -> bool {
    has_tool(body) || has_history(body)
}

pub(crate) fn has_tool(body: &Value) -> bool {
    definition(body).is_some()
}

pub(crate) fn definition(body: &Value) -> Option<&Value> {
    body["tools"]
        .as_array()?
        .iter()
        .find(|tool| tool["type"] == TOOL_TYPE)
}

pub(crate) fn has_history(body: &Value) -> bool {
    history_blocks(body)
        .any(|block| is_advisor_call(block) || block["type"] == "advisor_tool_result")
}

pub(crate) fn pending_call(messages: &[Message]) -> Option<&Block> {
    let mut resolved = BTreeSet::new();
    for message in messages.iter().rev() {
        if message.role == Role::User {
            if !message
                .blocks
                .iter()
                .any(|block| matches!(block, Block::ToolResult { .. }))
            {
                break;
            }
            continue;
        }
        for block in message.blocks.iter().rev() {
            let raw = match block {
                Block::Opaque {
                    provider: Provider::Anthropic,
                    raw,
                }
                | Block::AdvisorCall { raw, .. } => raw,
                _ => continue,
            };
            if raw["type"] == "advisor_tool_result" {
                resolved.extend(raw["tool_use_id"].as_str());
            } else if is_advisor_call(raw)
                && raw["id"].as_str().is_some_and(|id| !resolved.contains(id))
            {
                return Some(block);
            }
        }
    }
    None
}

pub fn pending_advisor_model(messages: &[Message]) -> Option<&str> {
    match pending_call(messages)? {
        Block::AdvisorCall { model, .. } => Some(model),
        _ => None,
    }
}

pub(crate) fn bind_pending_calls(blocks: &mut [Block], model: &str) {
    let mut resolved = BTreeSet::new();
    for block in blocks.iter_mut().rev() {
        let Block::Opaque {
            provider: Provider::Anthropic,
            raw,
        } = block
        else {
            continue;
        };
        if raw["type"] == "advisor_tool_result" {
            resolved.extend(raw["tool_use_id"].as_str().map(str::to_owned));
        } else if is_advisor_call(raw)
            && raw["id"].as_str().is_some_and(|id| !resolved.contains(id))
        {
            *block = Block::AdvisorCall {
                raw: raw.take(),
                model: model.to_owned(),
            };
        }
    }
}

fn is_thinking(block: &Block) -> bool {
    matches!(block, Block::Opaque { provider: Provider::Anthropic, raw }
        if matches!(raw["type"].as_str(), Some("thinking" | "redacted_thinking")))
}

fn is_compaction(block: &Block) -> bool {
    matches!(block, Block::Opaque { provider: Provider::Anthropic, raw }
        if raw["type"] == "compaction")
}

pub(crate) fn requires_thinking_binding(
    messages: &[Message],
    advisor: Option<&str>,
    allow_existing_mismatches: bool,
) -> bool {
    let mut retained_thinking = false;
    let mut drop_mismatched = false;
    for message in messages
        .iter()
        .rev()
        .filter(|message| message.role == Role::Assistant)
    {
        let mut binding: Option<&AdvisorThinkingBinding> = None;
        for block in message.blocks.iter().rev() {
            if is_compaction(block) {
                return retained_thinking && drop_mismatched;
            }
            if let Block::AdvisorThinkingBinding(state) = block {
                binding = Some(state);
                drop_mismatched |= state.drop_mismatched;
            } else if is_thinking(block) {
                retained_thinking = true;
                drop_mismatched |= allow_existing_mismatches
                    || binding.is_some_and(|state| state.model.as_deref() != advisor);
            }
            if retained_thinking && drop_mismatched {
                return true;
            }
        }
    }
    false
}

pub(crate) fn record_thinking_binding(
    blocks: &mut Vec<Block>,
    mut binding: AdvisorThinkingBinding,
) {
    let boundary = blocks.iter().rposition(is_compaction);
    binding.drop_mismatched &= boundary.is_none();
    if binding.drop_mismatched
        || blocks[boundary.map_or(0, |index| index + 1)..]
            .iter()
            .any(is_thinking)
    {
        blocks.push(Block::AdvisorThinkingBinding(binding));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pairing_rejection_requires_both_models_and_a_compatibility_error() {
        let request = json!({
            "model":"claude-sonnet-4-6",
            "tools":[{"type":TOOL_TYPE,"model":"claude-opus-4-8"}]
        });
        let error = |status, message| ModelError::Http {
            status,
            body: json!({"error":{"type":"invalid_request_error","message":message}}).to_string(),
            retry_after: None,
        };
        let incompatible =
            "Advisor model claude-opus-4-8 is not compatible with claude-sonnet-4-6.";
        assert!(matches!(
            rejected(&error(400, incompatible), &request),
            Some(Rejection::Pairing)
        ));
        for (status, detail) in [
            (422, incompatible),
            (
                400,
                "Advisor model claude-opus-4-8 is not supported alongside claude-sonnet-4-60.",
            ),
            (
                400,
                "Account cannot access advisor claude-opus-4-8 or executor claude-sonnet-4-6.",
            ),
            (
                400,
                "claude-opus-4-8 and claude-sonnet-4-6 do not support the requested output format.",
            ),
        ] {
            assert!(rejected(&error(status, detail), &request).is_none());
        }
    }

    #[test]
    fn conversation_resets_preserve_gateway_rejections_and_ignore_stale_pairing_failures() {
        let availability = AdvisorAvailability::default();
        let other = availability.new_conversation();
        let endpoint = "https://example.test";
        availability.reject(endpoint);
        let first = availability.pairing_state().0;
        availability.reject_pairing(first);
        assert!(availability.clone().pairing_rejected());
        assert!(!other.pairing_rejected());
        assert!(!other.allowed(endpoint));
        availability.reset_pairing();
        availability.reject_pairing(first);
        assert!(!availability.pairing_rejected());
        assert!(!availability.allowed(endpoint));
    }
}
