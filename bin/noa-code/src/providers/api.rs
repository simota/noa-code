use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use noa_code_anthropic::{
    AdvisorAvailability, AdvisorReader, AnthropicClient, ApiKeySource, AwsCredentialProvider,
    BetaReader, CloudGateway, CloudGatewayProtocol, ExtraBodyReader, GatewayReader,
    ModelAvailability, ModelBehavior, NetworkOptions, RequestClass, strip_extended_context_suffix,
};
use noa_code_core::{ModelError, TurnEffort};
use serde_json::{Map, Value, json};

use super::gateway::is_first_party_api;
use super::{CloudStatus, GatewaySnapshot, GatewaySnapshotReader, SdkKeySource};
use crate::api_key_helper::ApiKeyHelper;
use crate::model_diagnostics::ModelDiagnostics;
use crate::settings::{model_output_cap, recognized_request_model};

#[derive(Clone)]
pub struct Api {
    pub key: String,
    pub(super) key_source: SdkKeySource,
    pub base: String,
    pub(super) cloud_gateway: Option<CloudGateway>,
    pub(crate) extra_body: Map<String, Value>,
    pub(crate) extra_body_reader: Option<ExtraBodyReader>,
    pub(crate) turn_effort: Option<TurnEffort>,
    pub(crate) advisor_model: Option<String>,
    pub(crate) advisor_reader: Option<AdvisorReader>,
    pub(crate) advisor_availability: AdvisorAvailability,
    pub(crate) betas: Vec<String>,
    pub(crate) beta_reader: Option<BetaReader>,
    pub(crate) custom_headers: String,
    pub(crate) auth_token: String,
    pub(crate) key_helper: Option<Arc<ApiKeyHelper>>,
    aws_credentials: Option<Arc<AwsCredentialProvider>>,
    pub(crate) gateway_reader: Option<GatewaySnapshotReader>,
    pub(crate) model_diagnostics: Option<Arc<ModelDiagnostics>>,
    pub(crate) rate_limits: Option<noa_code_anthropic::RateLimitTracker>,
    pub(crate) telemetry: Option<Arc<dyn noa_code_anthropic::ApiTelemetry>>,
    pub(crate) network_environment: BTreeMap<String, String>,
    pub(crate) request_class: RequestClass,
    pub(crate) headers_helper: Option<Arc<crate::custom_headers_helper::CustomHeadersHelper>>,
    pub(super) max_output_tokens: Option<u32>,
    model_availability: ModelAvailability,
    pub(super) model_behaviors: BTreeMap<String, ModelBehavior>,
    pub(super) model_overrides: BTreeMap<String, String>,
    pub(super) model_caching: crate::settings::ModelCaching,
}

impl Api {
    pub(crate) fn fork_advisor_context(&mut self) {
        self.advisor_availability = self.advisor_availability.new_conversation();
    }

    pub(crate) fn supports_advisor(&self) -> bool {
        noa_code_anthropic::supports_advisor_gateway(self.cloud_gateway.as_ref())
    }

    pub(crate) fn uses_llm_gateway(&self) -> bool {
        self.cloud_gateway.is_none() && !is_first_party_api(&self.base)
    }

    pub(crate) fn connection_status(&self, model: &str) -> Option<CloudStatus> {
        let connection = match &self.gateway_reader {
            Some(read) => read().ok()?,
            None => self.gateway_snapshot(),
        };
        connection.connection_status(model, &self.model_overrides)
    }

    pub(crate) fn new(key: String, base: String) -> Self {
        Self {
            key_source: SdkKeySource::configured(!key.is_empty(), false),
            key,
            base,
            cloud_gateway: None,
            extra_body: Map::new(),
            extra_body_reader: None,
            turn_effort: None,
            advisor_model: None,
            advisor_reader: None,
            advisor_availability: AdvisorAvailability::default(),
            betas: Vec::new(),
            beta_reader: None,
            custom_headers: String::new(),
            auth_token: String::new(),
            key_helper: None,
            aws_credentials: None,
            gateway_reader: None,
            model_diagnostics: None,
            rate_limits: None,
            telemetry: None,
            network_environment: BTreeMap::new(),
            request_class: RequestClass::Main,
            headers_helper: None,
            max_output_tokens: None,
            model_availability: ModelAvailability::default(),
            model_behaviors: BTreeMap::new(),
            model_overrides: BTreeMap::new(),
            model_caching: crate::settings::ModelCaching::default(),
        }
    }

    pub(crate) fn anthropic_client(self) -> AnthropicClient {
        let diagnostics = self.model_diagnostics;
        let reader = self.gateway_reader.map(|read| {
            Arc::new(move || {
                read()
                    .map(GatewaySnapshot::provider_connection)
                    .map_err(ModelError::Protocol)
            }) as GatewayReader
        });
        let mut client = AnthropicClient::new(self.key, self.base)
            .with_cloud_gateway(self.cloud_gateway)
            .with_turn_effort(self.turn_effort)
            .with_extra_body(self.extra_body)
            .with_extra_body_reader(self.extra_body_reader)
            .with_betas(self.betas, self.beta_reader)
            .with_custom_headers(self.custom_headers)
            .with_auth_token(self.auth_token)
            .with_api_key_source(
                self.key_helper
                    .map(|source| source as Arc<dyn ApiKeySource>),
            )
            .with_aws_credentials(self.aws_credentials)
            .with_gateway_reader(reader)
            .with_rate_limits(self.rate_limits)
            .with_telemetry(self.telemetry)
            .with_model_availability(self.model_availability)
            .with_network(NetworkOptions::from_lookup(|name| {
                self.network_environment.get(name).cloned()
            }))
            .with_request_class(self.request_class)
            .with_header_source(
                self.headers_helper
                    .map(|helper| helper as Arc<dyn noa_code_anthropic::HeaderSource>),
            );
        if let Some(diagnostics) = diagnostics {
            client = client.with_mcp_schema_retry_observer(move |name| {
                diagnostics.log(crate::model_diagnostics::LogLevel::Debug, "mcp", || {
                    format!("The API refused this tool's input schema for {name:?}. Retrying with an empty object schema.")
                });
            });
        }
        client
    }

    pub(crate) fn gateway_snapshot(&self) -> GatewaySnapshot {
        GatewaySnapshot {
            key: self.key.clone(),
            key_source: self.key_source,
            base: self.base.clone(),
            cloud_gateway: self.cloud_gateway.clone(),
            custom_headers: self.custom_headers.clone(),
            auth_token: self.auth_token.clone(),
            helper: self.key_helper.clone(),
            aws_credentials: self.aws_credentials.clone(),
            model_availability: self.model_availability.clone(),
        }
    }

    pub(crate) fn anthropic_client_for(self, model: String) -> AnthropicClient {
        let model_id = strip_extended_context_suffix(&model).unwrap_or(&model);
        let target = self.model_overrides.get(model_id);
        let provider_model_override = target.is_some();
        let mut behavior = self
            .model_behaviors
            .get(&model)
            .or_else(|| self.model_behaviors.get(model_id))
            .cloned()
            .unwrap_or_default();
        let model = match target {
            Some(target) => {
                behavior
                    .reference
                    .get_or_insert_with(|| model_id.to_owned());
                target.clone()
            }
            None => model,
        };
        let unrecognized = self
            .model_diagnostics
            .as_ref()
            .filter(|_| !recognized_request_model(behavior.reference.as_deref().unwrap_or(&model)))
            .cloned();
        let output_cap = model_output_cap(behavior.reference.as_deref().unwrap_or(&model));
        let max_output_tokens = self.max_output_tokens;
        let uncached = self.model_caching.disabled_for(&model);
        let mut client = self
            .anthropic_client()
            .with_model_behavior(behavior)
            .with_provider_model_override(provider_model_override);
        if let Some(diagnostics) = unrecognized {
            let model = model.clone();
            client =
                client.with_generation_observer(move || diagnostics.unrecognized_model(&model));
        }
        client.max_tokens = max_output_tokens
            .unwrap_or(client.max_tokens)
            .min(output_cap);
        if uncached {
            client = client.without_prompt_caching();
        }
        client.model = model;
        client
    }

    pub(crate) fn write_model_configuration(&self, frame: &mut Value) {
        frame["model_behaviors"] = self.encode_model_behaviors();
        frame["model_overrides"] = json!(self.model_overrides);
        frame["max_output_tokens"] = json!(self.max_output_tokens);
        frame["uncached_models"] = self.model_caching.encode();
        frame["network_environment"] = json!(self.network_environment);
        frame["request_class"] = json!(self.request_class.name());
        frame["headers_helper"] = self.headers_helper.as_ref().map_or(
            Value::Null,
            |helper| json!({"command": helper.command(), "ttl_ms": helper.ttl_ms()}),
        );
        frame["advisor_model"] = json!(match &self.advisor_reader {
            Some(read) => read(None),
            None => self.advisor_model.clone(),
        });
        if let Some(diagnostics) = &self.model_diagnostics {
            frame["model_diagnostics"] = diagnostics.encode();
        }
    }

    pub(crate) fn read_model_configuration(&mut self, frame: &Value) -> io::Result<()> {
        self.model_overrides = serde_json::from_value::<Option<BTreeMap<String, String>>>(
            frame["model_overrides"].clone(),
        )?
        .unwrap_or_default();
        self.max_output_tokens = serde_json::from_value(frame["max_output_tokens"].clone())?;
        self.model_caching = crate::settings::ModelCaching::decode(
            &frame["uncached_models"],
            self.model_overrides.clone(),
        );
        self.network_environment = serde_json::from_value::<Option<BTreeMap<String, String>>>(
            frame["network_environment"].clone(),
        )?
        .unwrap_or_default();
        self.headers_helper = match &frame["headers_helper"] {
            Value::Null => None,
            helper => Some(Arc::new(
                crate::custom_headers_helper::CustomHeadersHelper::new(
                    helper["command"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("invalid customHeadersHelper frame"))?
                        .into(),
                    &std::env::current_dir()?,
                    helper["ttl_ms"]
                        .as_u64()
                        .ok_or_else(|| io::Error::other("invalid customHeadersHelper frame"))?,
                ),
            )),
        };
        self.request_class = frame["request_class"]
            .as_str()
            .and_then(RequestClass::parse)
            .unwrap_or_default();
        self.advisor_model = serde_json::from_value(frame["advisor_model"].clone())?;
        self.model_diagnostics =
            ModelDiagnostics::decode(&frame["model_diagnostics"])?.map(Arc::new);
        self.decode_model_behaviors(&frame["model_behaviors"])
    }

    fn encode_model_behaviors(&self) -> Value {
        Value::Object(
            self.model_behaviors
                .iter()
                .map(|(id, behavior)| {
                    (
                        id.clone(),
                        json!({
                            "reference": behavior.reference,
                            "supported_capabilities": behavior.supported_capabilities
                        }),
                    )
                })
                .collect(),
        )
    }

    fn decode_model_behaviors(&mut self, value: &Value) -> io::Result<()> {
        if value.is_null() {
            return Ok(());
        }
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid worker model configuration",
            )
        };
        self.model_behaviors = value
            .as_object()
            .ok_or_else(invalid)?
            .iter()
            .map(|(id, behavior)| {
                let field = |name| {
                    serde_json::from_value::<Option<String>>(behavior[name].clone())
                        .map_err(|_| invalid())
                };
                Ok((
                    id.clone(),
                    ModelBehavior {
                        reference: field("reference")?,
                        supported_capabilities: field("supported_capabilities")?,
                    },
                ))
            })
            .collect::<io::Result<_>>()?;
        Ok(())
    }

    pub(crate) fn apply_gateway(&mut self, snapshot: GatewaySnapshot) {
        self.key = snapshot.key;
        self.key_source = snapshot.key_source;
        self.base = snapshot.base;
        self.cloud_gateway = snapshot.cloud_gateway;
        self.custom_headers = snapshot.custom_headers;
        self.auth_token = snapshot.auth_token;
        self.key_helper = snapshot.helper;
        self.aws_credentials = snapshot.aws_credentials;
        self.model_availability = snapshot.model_availability;
    }

    pub(crate) fn model_availability_source(
        &self,
    ) -> impl Fn() -> Option<ModelAvailability> + Send + Sync + use<> {
        let reader = self.gateway_reader.clone();
        let availability = self.model_availability.clone();
        move || match &reader {
            Some(read) => read().ok().map(|snapshot| snapshot.model_availability),
            None => Some(availability.clone()),
        }
    }

    pub(crate) fn model_access_scope(&self) -> Option<String> {
        let connection = match &self.gateway_reader {
            Some(read) => read().ok()?,
            None => self.gateway_snapshot(),
        };
        let gateway = connection.cloud_gateway.as_ref()?;
        match gateway.protocol() {
            CloudGatewayProtocol::Bedrock => Some(format!(
                "bedrock {} {}",
                connection.base,
                gateway
                    .bedrock_region()
                    .map_or("", |region| region.name.as_str())
            )),
            CloudGatewayProtocol::Vertex { project, region } => {
                Some(format!("vertex {} {project} {region}", connection.base))
            }
            _ => None,
        }
    }

    pub(crate) fn request_extra_body(&self) -> Map<String, Value> {
        self.extra_body_reader
            .as_ref()
            .map_or_else(|| self.extra_body.clone(), |read| read())
    }

    pub(crate) fn request_betas(&self) -> Vec<String> {
        self.beta_reader
            .as_ref()
            .map_or_else(|| self.betas.clone(), |read| read())
    }
}
