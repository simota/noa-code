mod advisor_requests;
mod authentication;
mod cloud_gateway_requests;
mod compaction_requests;
mod fast_mode_requests;
mod message_blocks;
mod model_checks;
mod prompt_cache;
mod request_bodies;
mod request_features;
mod request_retries;
mod stream_watchdogs;
mod tool_search_requests;
mod transport_options;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use noa_code_core::{
    AdvisorThinkingBinding, Block, Image, Message, ModelClient, ModelError, Pdf, Request, Role,
    ToolResultPart, ToolSearchCatalog, ToolSpec,
};
use reqwest::header::{ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING};
use serde_json::{Map, Value, json};

use super::*;
use crate::auth::BEDROCK_SERVICE_TIER_HEADER;
use crate::fast_mode::FAST_RETRY_DELAY;
use crate::message_json::message_json;
use crate::request_body::{COMPACTION_BETA, FALLBACK_BETA, FAST_MODE_BETA, INTERLEAVED_BETA};

fn configured(base: &str, pairs: &'static [(&'static str, &'static str)]) -> AnthropicClient {
    AnthropicClient::new("fixture".into(), base.into()).with_network(NetworkOptions::from_lookup(
        |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        },
    ))
}

fn featured(base: &str, variables: &[(&str, &str)]) -> AnthropicClient {
    let variables: Vec<(String, String)> = variables
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    AnthropicClient::new("fixture".into(), base.into()).with_network(NetworkOptions::from_lookup(
        |name| {
            variables
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        },
    ))
}

fn empty_request() -> Request<'static> {
    Request {
        system: "",
        tools: &[],
        messages: &[],
    }
}
