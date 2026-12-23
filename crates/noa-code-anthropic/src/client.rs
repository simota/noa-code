use std::sync::{Arc, OnceLock};

use noa_code_core::{PromptCache, TurnEffort};
use serde_json::{Map, Value};

use crate::auth::{ApiKeySource, HeaderSource};
use crate::fast_mode::FastModeCooldown;
use crate::gateway_connection::GatewayReader;
use crate::model_availability::ModelAvailability;
use crate::transport::plain_client;
use crate::{
    AdvisorAvailability, ApiTelemetry, AwsCredentialProvider, CertStore, CloudGateway,
    DEFAULT_MODEL, ModelBehavior, NetworkOptions, RateLimitTracker, RequestClass, RequestFeatures,
    ThinkingConfig, TimeoutSettings, mtls, tool_schema_retry, web,
};

const DEFAULT_NONSTREAMING_TIMEOUT_RETRIES: u32 = 2;

pub type ExtraBodyReader = Arc<dyn Fn() -> Map<String, Value> + Send + Sync>;
pub type BetaReader = Arc<dyn Fn() -> Vec<String> + Send + Sync>;
pub type AdvisorReader = Arc<dyn Fn(Option<&str>) -> Option<String> + Send + Sync>;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum CacheTtl {
    Disabled,
    #[default]
    FiveMinutes,
    OneHour,
}

#[derive(Clone)]
pub struct AnthropicClient {
    pub(crate) http: reqwest::Client,
    pub(crate) scoped_http: Arc<OnceLock<reqwest::Client>>,
    pub(crate) api_key: String,
    pub(crate) base_url: String,
    pub(crate) cloud_gateway: Option<CloudGateway>,
    pub(crate) advisor_model: Option<String>,
    pub(crate) advisor_reader: Option<AdvisorReader>,
    pub(crate) advisor_availability: AdvisorAvailability,
    pub(crate) prompt_cache: PromptCache,
    pub(crate) cache_ttl: CacheTtl,
    pub model: String,
    pub(crate) provider_model_override: bool,
    pub(crate) model_behavior: ModelBehavior,
    pub effort: String,
    pub(crate) turn_effort: Option<TurnEffort>,
    pub max_tokens: u32,
    pub compaction: bool,
    pub(crate) compaction_trigger: Option<u32>,
    pub(crate) local_compaction: bool,
    pub(crate) thinking: ThinkingConfig,
    pub(crate) fast_mode: Option<FastModeCooldown>,
    pub(crate) extra_body: Map<String, Value>,
    pub(crate) extra_body_reader: Option<ExtraBodyReader>,
    pub(crate) betas: Vec<String>,
    beta_reader: Option<BetaReader>,
    pub(crate) custom_headers: String,
    pub(crate) auth_token: String,
    pub(crate) api_key_source: Option<Arc<dyn ApiKeySource>>,
    pub(crate) aws_credentials: Option<Arc<AwsCredentialProvider>>,
    pub(crate) gateway_reader: Option<GatewayReader>,
    pub(crate) on_generation: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) on_mcp_schema_retry: Option<tool_schema_retry::Observer>,
    pub(crate) rate_limits: Option<RateLimitTracker>,
    pub(crate) model_availability: ModelAvailability,
    pub(crate) local_fetch: web::LocalFetch,
    pub(crate) web_fetch_client: Option<web::WebFetchClientReader>,
    pub timeouts: TimeoutSettings,
    pub(crate) skip_stream_damage_check: bool,
    pub(crate) gateway_hints: Option<bool>,
    pub(crate) request_class: RequestClass,
    pub(crate) mtls: Option<Arc<mtls::MtlsClients>>,
    pub(crate) cert_store: CertStore,
    pub(crate) uncompressed_responses: bool,
    pub(crate) gzip_request_bodies: bool,
    pub(crate) header_source: Option<Arc<dyn HeaderSource>>,
    pub(crate) skip_nonstreaming_fallback: bool,
    pub(crate) nonstreaming_timeout_retries: u32,
    pub(crate) non_streaming: bool,
    pub(crate) features: RequestFeatures,
    caching_off: bool,
    pub(crate) telemetry: Option<Arc<dyn ApiTelemetry>>,
}

impl AnthropicClient {
    pub fn new(api_key: String, base_url: String) -> Self {
        Self {
            http: plain_client(CertStore::default()),
            scoped_http: Arc::default(),
            api_key,
            base_url,
            cloud_gateway: None,
            advisor_model: None,
            advisor_reader: None,
            advisor_availability: AdvisorAvailability::default(),
            prompt_cache: PromptCache::default(),
            cache_ttl: CacheTtl::default(),
            model: DEFAULT_MODEL.into(),
            provider_model_override: false,
            model_behavior: ModelBehavior::default(),
            effort: "high".into(),
            turn_effort: None,
            max_tokens: 64_000,
            compaction: false,
            compaction_trigger: None,
            local_compaction: false,
            thinking: ThinkingConfig::default(),
            fast_mode: None,
            extra_body: Map::new(),
            extra_body_reader: None,
            betas: Vec::new(),
            beta_reader: None,
            custom_headers: String::new(),
            auth_token: String::new(),
            api_key_source: None,
            aws_credentials: None,
            gateway_reader: None,
            on_generation: None,
            on_mcp_schema_retry: None,
            rate_limits: None,
            model_availability: ModelAvailability::default(),
            local_fetch: web::LocalFetch::default(),
            web_fetch_client: None,
            timeouts: TimeoutSettings::default(),
            skip_stream_damage_check: false,
            gateway_hints: None,
            request_class: RequestClass::Main,
            mtls: None,
            cert_store: CertStore::default(),
            uncompressed_responses: false,
            gzip_request_bodies: true,
            header_source: None,
            skip_nonstreaming_fallback: false,
            nonstreaming_timeout_retries: DEFAULT_NONSTREAMING_TIMEOUT_RETRIES,
            non_streaming: false,
            features: RequestFeatures::default(),
            caching_off: false,
            telemetry: None,
        }
    }

    pub fn with_prompt_cache(mut self, prompt_cache: PromptCache) -> Self {
        self.prompt_cache = prompt_cache;
        self
    }

    pub fn with_cloud_gateway(mut self, gateway: Option<CloudGateway>) -> Self {
        self.cloud_gateway = gateway;
        self
    }

    pub fn with_advisor(
        mut self,
        model: Option<String>,
        reader: Option<AdvisorReader>,
        availability: AdvisorAvailability,
    ) -> Self {
        self.advisor_model = model;
        self.advisor_reader = reader;
        self.advisor_availability = availability;
        self
    }

    pub fn with_turn_effort(mut self, effort: Option<TurnEffort>) -> Self {
        self.turn_effort = effort;
        self
    }

    pub(crate) fn effort_override(&self) -> Option<String> {
        self.turn_effort
            .as_ref()
            .and_then(|effort| effort(&self.model, &self.effort))
    }

    pub fn with_cache_ttl(mut self, ttl: CacheTtl) -> Self {
        if !self.caching_off {
            self.cache_ttl = ttl;
        }
        self
    }

    pub fn without_prompt_caching(mut self) -> Self {
        self.caching_off = true;
        self.cache_ttl = CacheTtl::Disabled;
        self
    }

    pub fn with_compaction_trigger(mut self, tokens: u32) -> Self {
        self.compaction = true;
        self.compaction_trigger = Some(tokens);
        self.local_compaction = false;
        self
    }

    pub fn with_overflow_compaction(mut self) -> Self {
        self.compaction = false;
        self.compaction_trigger = None;
        self.local_compaction = true;
        self
    }

    pub fn with_local_compaction_trigger(mut self, tokens: u32) -> Self {
        self.compaction = false;
        self.compaction_trigger = Some(tokens);
        self.local_compaction = true;
        self
    }

    pub fn with_thinking(mut self, thinking: ThinkingConfig) -> Self {
        self.thinking = thinking;
        self
    }

    pub fn with_model_behavior(mut self, behavior: ModelBehavior) -> Self {
        self.model_behavior = behavior;
        self
    }

    pub fn with_provider_model_override(mut self, enabled: bool) -> Self {
        self.provider_model_override = enabled;
        self
    }

    pub fn with_fast_mode(mut self, cooldown: Option<FastModeCooldown>) -> Self {
        self.fast_mode = cooldown;
        self
    }

    pub fn with_extra_body(mut self, fields: Map<String, Value>) -> Self {
        self.extra_body = fields;
        self
    }

    pub fn with_extra_body_reader(mut self, reader: Option<ExtraBodyReader>) -> Self {
        self.extra_body_reader = reader;
        self
    }

    pub fn with_betas(mut self, betas: Vec<String>, reader: Option<BetaReader>) -> Self {
        self.betas = betas;
        self.beta_reader = reader;
        self
    }

    pub(crate) fn extra_betas(&self) -> Vec<String> {
        self.beta_reader
            .as_ref()
            .map_or_else(|| self.betas.clone(), |read| read())
    }

    pub fn with_network(mut self, network: NetworkOptions) -> Self {
        self.timeouts = network.timeouts;
        self.skip_stream_damage_check = network.skip_stream_damage_check;
        self.gateway_hints = network.gateway_hints;
        self.skip_nonstreaming_fallback = network.skip_nonstreaming_fallback;
        self.features = network.features;
        self.nonstreaming_timeout_retries = network
            .nonstreaming_timeout_retries
            .unwrap_or(DEFAULT_NONSTREAMING_TIMEOUT_RETRIES);
        self.uncompressed_responses = network.uncompressed_responses;
        self.gzip_request_bodies = network.gzip_request_bodies;
        let store_changed = self.cert_store != network.cert_store;
        if store_changed {
            self.cert_store = network.cert_store;
            self.http = plain_client(self.cert_store);
            self.scoped_http = Arc::default();
        }
        if store_changed
            || self.mtls.as_ref().map(|mtls| mtls.certificate())
                != network.client_certificate.as_ref()
        {
            self.mtls = network
                .client_certificate
                .map(|certificate| Arc::new(mtls::MtlsClients::new(certificate)));
        }
        self
    }

    pub fn with_header_source(mut self, source: Option<Arc<dyn HeaderSource>>) -> Self {
        self.header_source = source;
        self
    }

    pub fn with_request_class(mut self, class: RequestClass) -> Self {
        self.request_class = class;
        self
    }

    pub fn with_telemetry(mut self, telemetry: Option<Arc<dyn ApiTelemetry>>) -> Self {
        self.telemetry = telemetry;
        self
    }

    pub fn with_custom_headers(mut self, configured: String) -> Self {
        self.custom_headers = configured;
        self
    }

    pub fn with_generation_observer(mut self, observe: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_generation = Some(Arc::new(observe));
        self
    }

    pub fn with_mcp_schema_retry_observer(
        mut self,
        observe: impl Fn(&str) + Send + Sync + 'static,
    ) -> Self {
        self.on_mcp_schema_retry = Some(Arc::new(observe));
        self
    }

    pub fn with_rate_limits(mut self, limits: Option<RateLimitTracker>) -> Self {
        self.rate_limits = limits;
        self
    }

    pub fn with_auth_token(mut self, token: String) -> Self {
        self.auth_token = token;
        self
    }

    pub fn with_api_key_source(mut self, source: Option<Arc<dyn ApiKeySource>>) -> Self {
        self.api_key_source = source;
        self
    }

    pub fn with_aws_credentials(mut self, provider: Option<Arc<AwsCredentialProvider>>) -> Self {
        self.aws_credentials = provider;
        self
    }

    pub fn with_gateway_reader(mut self, reader: Option<GatewayReader>) -> Self {
        self.gateway_reader = reader;
        self
    }

    pub fn with_model_availability(mut self, availability: ModelAvailability) -> Self {
        self.model_availability = availability;
        self
    }
}
