use std::sync::Arc;

use serde_json::{Value, json};

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct TokenUsage {
    pub input_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_write_input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub web_search_requests: Option<u64>,
    pub web_search_pricing: Option<WebSearchPricing>,
    pub fast: bool,
    pub one_hour_cache_write_input_tokens: Option<u64>,
    pub inference_geo: Option<InferenceGeo>,
    pub advisor_usage: Arc<[AdvisorUsage]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvisorUsage {
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_write_input_tokens: u64,
    pub one_hour_cache_write_input_tokens: Option<u64>,
}

impl AdvisorUsage {
    pub fn from_json(value: &Value) -> Option<Self> {
        let count = |field: &str| match &value[field] {
            Value::Null => Some(0),
            value => value.as_u64(),
        };
        Some(Self {
            model: value["model"].as_str()?.to_owned(),
            input_tokens: value["input_tokens"].as_u64()?,
            output_tokens: value["output_tokens"].as_u64()?,
            cache_read_input_tokens: count("cache_read_input_tokens")?,
            cache_write_input_tokens: count("cache_creation_input_tokens")?,
            one_hour_cache_write_input_tokens: value["cache_creation"]["ephemeral_1h_input_tokens"]
                .as_u64(),
        })
    }

    fn to_json(&self) -> Value {
        let mut value = json!({
            "model": self.model,
            "input_tokens": self.input_tokens,
            "output_tokens": self.output_tokens,
            "cache_read_input_tokens": self.cache_read_input_tokens,
            "cache_creation_input_tokens": self.cache_write_input_tokens,
        });
        if let Some(tokens) = self.one_hour_cache_write_input_tokens {
            value["cache_creation"] = json!({"ephemeral_1h_input_tokens":tokens});
        }
        value
    }
}

impl TokenUsage {
    pub fn encode_advisor_usage(&self) -> Value {
        let usage = self.advisor_usage.iter().map(AdvisorUsage::to_json);
        Value::Array(usage.collect())
    }

    pub fn decode_advisor_usage(value: &Value) -> Option<Arc<[AdvisorUsage]>> {
        if value.is_null() {
            return Some(Arc::default());
        }
        value
            .as_array()?
            .iter()
            .map(AdvisorUsage::from_json)
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebSearchPricing {
    ClaudeApi,
    VertexAi,
}

impl WebSearchPricing {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "claude_api" => Some(Self::ClaudeApi),
            "vertex_ai" => Some(Self::VertexAi),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeApi => "claude_api",
            Self::VertexAi => "vertex_ai",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferenceGeo {
    Global,
    Us,
}

impl InferenceGeo {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "global" => Some(Self::Global),
            "us" => Some(Self::Us),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Us => "us",
        }
    }
}
