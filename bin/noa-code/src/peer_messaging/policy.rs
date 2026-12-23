use std::time::Duration;

use noa_code_tools::{ClaudePermissionMode, PermissionRules};
use serde_json::{Map, Value};

use super::Inbound;
use super::inbox::expired;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct DeliveryPolicy {
    pub(super) bypass: bool,
    pub(super) inbound: Option<Inbound>,
}

impl DeliveryPolicy {
    pub(super) fn from_record(record: &Map<String, Value>) -> Self {
        Self {
            inbound: record.get("inbound").and_then(Inbound::parse),
            bypass: record.get("bypass") == Some(&Value::Bool(true)),
        }
    }

    pub(super) fn for_sender(self, sender_bypass: bool, own_child: bool) -> Inbound {
        let sender_bypass = if own_child {
            self.bypass
        } else {
            sender_bypass
        };
        Inbound::decision(self.inbound, self.bypass, sender_bypass)
    }

    pub(super) fn decision(self, item: &Value) -> Inbound {
        if self.inbound.is_none() && item["approved"] == true {
            Inbound::Accept
        } else {
            self.for_sender(item["bypass"] == true, item["own_child"] == true)
        }
    }

    pub(super) fn held_attention(
        self,
        item: &Value,
        now: u64,
        deadline: Option<Duration>,
        review: bool,
    ) -> bool {
        expired(item, now, deadline)
            || match self.inbound {
                None => {
                    self.decision(item) == Inbound::Hold
                        && (review || item["held_since_ms"].is_null())
                }
                Some(Inbound::Hold) => {
                    item["hold_noticed"] != true || !item["held_since_ms"].is_null()
                }
                _ => false,
            }
    }
}

pub(crate) struct DeliveryReview {
    pub(crate) terminal: bool,
    pub(crate) expires: bool,
}

pub(super) fn bypass(rules: &PermissionRules, plan_bypasses: bool) -> bool {
    match rules.active_mode() {
        Some(ClaudePermissionMode::BypassPermissions) => true,
        Some(ClaudePermissionMode::Plan) => plan_bypasses,
        _ => false,
    }
}
