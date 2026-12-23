mod advisor;
mod auth;
mod aws_credentials;
mod bedrock_stream;
mod client;
mod cloud_gateway;
mod fast_mode;
mod gateway_connection;
mod headers;
mod message_json;
mod model_availability;
mod model_client;
mod model_confirmation;
mod model_request;
mod models;
mod mtls;
mod network;
mod rate_limits;
mod request_body;
mod request_telemetry;
mod routing;
mod sigv4;
mod stream;
mod streaming;
mod telemetry;
mod thinking;
mod timeouts;
mod token_count;
mod tool_schema_retry;
mod tool_search;
mod transport;
mod web;

pub use advisor::{
    AdvisorAvailability, AdvisorResult, advisor_rank, advisor_result, pending_advisor_model,
    supports_advisor_gateway,
};
pub use auth::{ApiKeyFuture, ApiKeySource, HeaderFuture, HeaderSource};
pub use aws_credentials::{
    AWS_CHAIN_ENVIRONMENT, AwsAuthConfig, AwsCredentialProvider, AwsCredentials, CommandOutput,
};
pub use client::{AdvisorReader, AnthropicClient, BetaReader, CacheTtl, ExtraBodyReader};
pub use cloud_gateway::{
    BedrockRegion, BedrockRegionSource, CloudGateway, CloudGatewayProtocol, bedrock_endpoint,
    is_mantle_model, mantle_endpoint, valid_bedrock_region, valid_vertex_region, vertex_endpoint,
    vertex_model_id,
};
pub use fast_mode::{FastModeCooldown, supports_fast_mode};
pub use gateway_connection::{GatewayConnection, GatewayReader};
pub use headers::{AUTH_TOKEN_ENV, CUSTOM_HEADERS_ENV, gateway_headers_authenticate};
pub use message_json::{pdf_json, tool_result_content};
pub use model_availability::{ModelAvailability, ModelUnavailability};
pub use models::{GatewayModel, GatewayModelCatalog, parse_gateway_models};
pub use mtls::ClientCertificate;
pub use network::{
    ALWAYS_ENABLE_EFFORT, CERT_STORE, CertStore, DISABLE_BEDROCK_CONTENT_TYPE_DEFAULT,
    DISABLE_BEDROCK_CONTENT_TYPE_GUARD, DISABLE_INTERLEAVED_THINKING,
    DISABLE_NONSTREAMING_FALLBACK, DISABLE_REPLAYED_THINKING_PROBE, DISABLE_RESPONSE_COMPRESSION,
    DISABLE_STREAM_DAMAGE_CHECK, FINE_GRAINED_TOOL_STREAMING, GATEWAY_HINT_HEADERS,
    GZIP_REQUEST_BODIES, NODE_EXTRA_CA_CERTS, NONSTREAMING_TIMEOUT_RETRIES, NetworkOptions,
    PROXY_VARIABLES, RequestClass, RequestFeatures,
};
pub use rate_limits::{
    GatewayUsage, GatewayUsageStatus, RateLimitTracker, RateLimitWindow, RateLimits,
    SpendLimitDetails,
};
pub use telemetry::{ApiRequestFinish, ApiRequestHeaders, ApiRequestStart, ApiTelemetry};
pub use thinking::{
    ModelBehavior, ThinkingConfig, ThinkingDisplay, ThinkingMode, thinking_required,
};
pub use timeouts::{Connection, TimeoutSettings, Timeouts};
pub use web::WebFetchTiming;

use crate::auth::RequestOverrides;
use crate::headers::CustomHeaders;
use crate::message_json::bounded_tool_use_name;
use crate::transport::context_overflow;

pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
pub const DEFAULT_MODEL: &str = "claude-opus-5-5";
const API_VERSION: &str = "2026-10-21";
pub const MIN_SERVER_COMPACTION_TOKENS: u32 = 50_000;

pub fn strip_extended_context_suffix(model: &str) -> Option<&str> {
    model
        .strip_suffix("[1m]")
        .or_else(|| model.strip_suffix("[1M]"))
}

#[cfg(test)]
mod tests;
