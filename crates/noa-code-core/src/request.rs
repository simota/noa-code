use serde_json::Value;

use crate::{Block, Message, ToolSpec};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    Interrupted,
    EndTurn,
    ToolUse,
    Continue,
    MaxTokens,
    Refusal(Option<String>),
    ContextExceeded,
    Failed(String),
    Other(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    pub blocks: Vec<Block>,
    pub stop: StopReason,
    pub cached_input_tokens: Option<u64>,
}

pub struct Request<'a> {
    pub system: &'a str,
    pub tools: &'a [ToolSpec],
    pub messages: &'a [Message],
}

#[derive(Clone, Copy)]
pub struct ToolSearchCatalog<'a> {
    pub search_name: &'a str,
    pub definitions: &'a [ToolSpec],
}

impl ToolSearchCatalog<'_> {
    pub fn matched_names(content: &str) -> Vec<String> {
        let Ok(result) = serde_json::from_str::<Value>(content) else {
            return Vec::new();
        };
        result["matches"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum PromptCache {
    #[default]
    Conversation,
    StaticPrefix,
}
