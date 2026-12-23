use std::io;
use std::sync::Arc;

use noa_code_core::TokenUsage;
use serde_json::{Value, json};

use super::{extension_name, invalid};
use crate::{PromptCacheInputs, RecordedUsage};

#[derive(Default)]
pub struct SessionUsage {
    pub requests: Vec<RecordedUsage>,
    pub scheduled_runs: Vec<ScheduledRun>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduledRun {
    pub id: Arc<str>,
    pub prompt: String,
    pub cadence: String,
    pub unix_seconds: u64,
}

impl ScheduledRun {
    pub(super) fn encode(&self) -> Value {
        json!({"id":self.id.as_ref(),"prompt":self.prompt,"cadence":self.cadence,"unix_seconds":self.unix_seconds})
    }

    pub(super) fn decode(value: &Value) -> io::Result<Self> {
        let field = |key| invalid(format!("invalid scheduled run {key}"));
        Ok(Self {
            id: Arc::from(extension_name(&value["id"]).ok_or_else(|| field("id"))?),
            prompt: value["prompt"]
                .as_str()
                .ok_or_else(|| field("prompt"))?
                .to_owned(),
            cadence: extension_name(&value["cadence"])
                .ok_or_else(|| field("cadence"))?
                .to_owned(),
            unix_seconds: value["unix_seconds"]
                .as_u64()
                .ok_or_else(|| field("time"))?,
        })
    }
}

#[derive(Clone, Default)]
pub struct PromptCacheHistory {
    pub replies: Vec<PromptCacheReply>,
    pub awaiting_rebuild: bool,
}

#[derive(Clone)]
pub struct PromptCacheReply {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub inputs: Option<PromptCacheInputs>,
    pub tokens: TokenUsage,
    pub started_at: Option<u64>,
    pub expected_rebuild: bool,
}

impl PromptCacheHistory {
    pub fn record(&mut self, usage: &RecordedUsage, compacted_on_server: bool) {
        self.awaiting_rebuild |= compacted_on_server;
        if usage == &RecordedUsage::default() {
            return;
        }
        let writes = usage.tokens.cache_write_input_tokens.unwrap_or_default();
        let expected_rebuild = self.awaiting_rebuild && writes != 0;
        if !compacted_on_server || expected_rebuild {
            self.awaiting_rebuild = false;
        }
        self.replies.push(PromptCacheReply {
            model: usage.model.clone(),
            effort: usage.effort.clone(),
            inputs: usage
                .activity
                .as_ref()
                .and_then(|activity| activity.cache_inputs),
            tokens: usage.tokens.clone(),
            started_at: usage.activity.as_ref().map(|activity| {
                activity
                    .unix_seconds
                    .saturating_sub(usage.api_duration_ms.unwrap_or_default().div_ceil(1000))
            }),
            expected_rebuild,
        });
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplyMetadata {
    pub model: Option<String>,
    pub unix_seconds: Option<u64>,
}

impl From<&RecordedUsage> for ReplyMetadata {
    fn from(usage: &RecordedUsage) -> Self {
        Self {
            model: usage.model.clone(),
            unix_seconds: usage
                .activity
                .as_ref()
                .map(|activity| activity.unix_seconds),
        }
    }
}
