use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::client::AnthropicClient;
use crate::{CloudGateway, CloudGatewayProtocol};

pub(crate) const FAST_RETRY_DELAY: Duration = Duration::from_secs(30);

pub fn supports_fast_mode(model: &str) -> bool {
    matches!(
        model,
        "claude-fable-5-2" | "claude-mythos-5-2" | "claude-opus-5-5" | "claude-opus-5"
    )
}

#[derive(Clone, Default)]
pub struct FastModeCooldown(pub(crate) Arc<Mutex<Option<Instant>>>);

impl FastModeCooldown {
    pub fn until(&self) -> Option<Instant> {
        self.0
            .lock()
            .expect("fast mode cooldown")
            .filter(|until| *until > Instant::now())
    }

    pub(crate) fn pause(&self, delay: Option<Duration>) {
        let now = Instant::now();
        let until = now
            .checked_add(delay.unwrap_or(FAST_RETRY_DELAY))
            .unwrap_or(now + FAST_RETRY_DELAY);
        self.pause_until(until);
    }

    pub fn pause_until(&self, until: Instant) {
        let mut current = self.0.lock().expect("fast mode cooldown");
        *current = (*current).max(Some(until));
    }
}

impl AnthropicClient {
    pub(crate) fn available_fast_mode(&self) -> Option<&FastModeCooldown> {
        if self.uses_foundry_gateway()
            || self.uses_bedrock_gateway()
            || matches!(
                self.cloud_gateway.as_ref().map(CloudGateway::protocol),
                Some(
                    CloudGatewayProtocol::ClaudeAws { .. }
                        | CloudGatewayProtocol::ClaudeGoogleCloud { .. }
                )
            )
        {
            return None;
        }
        self.fast_mode.as_ref().filter(|state| {
            supports_fast_mode(self.model_behavior.reference_model(self.wire_model()))
                && state.until().is_none()
        })
    }
}

pub(crate) fn can_retry_at_standard_speed(body: &str) -> bool {
    // https://platform.claude.com/docs/en/api/cli/beta/messages/create#errors
    let error = serde_json::from_str::<Value>(body).ok();
    let code = error
        .as_ref()
        .and_then(|error| error["error"]["details"]["error_code"].as_str());
    !matches!(
        code,
        Some(
            "contract_spend_limit_reached"
                | "enforced_spend_limit_reached"
                | "compaction_unavailable"
        )
    )
}
