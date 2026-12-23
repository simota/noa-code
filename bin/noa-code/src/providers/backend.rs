use std::sync::Arc;

use noa_code_anthropic::{CacheTtl, DEFAULT_MODEL, FastModeCooldown, ThinkingConfig};
use noa_code_core::{ModelClient, PromptCache};
use noa_code_openai::OpenAiClient;

use super::background_gateway::unavailable_background_gateway;
use super::cloud_gateway::CloudProvider;
use super::gateway::{
    anthropic_gateway_base, anthropic_gateway_key, live_gateway, resolve_anthropic_gateway,
};
use super::network::DISABLE_PROXY_SCHEME_REPAIR;
use super::request_environment::{
    configured_betas, initial_extra_body, live_model_environment, parse_extra_body,
};
use super::{
    ANTHROPIC_BETAS, ANTHROPIC_EXTRA_BODY, Api, Backend, ClientCompaction, CloudStatus,
    DEFAULT_OPENAI_MODEL, SdkConnectionInfo, SdkKeySource, cloud_gateway_default_model,
    network_environment_values, proxy_scheme_error, requires_explicit_model,
};
use crate::settings::{GatewaySettings, Settings};

impl Backend {
    pub(crate) fn configured_connection_status(
        self,
        settings: &Settings,
        model: &str,
    ) -> Option<CloudStatus> {
        if self != Self::Anthropic {
            return None;
        }
        let config = settings.gateway_settings();
        let connection =
            resolve_anthropic_gateway(&config, settings.api_key_helper(), settings.bare()).ok()?;
        connection.connection_status(model, settings.model_overrides())
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Openai => "openai",
        }
    }

    pub fn model(self, requested: Option<String>) -> Result<String, String> {
        let model = requested.unwrap_or_else(|| match self {
            Self::Anthropic => cloud_gateway_default_model(&GatewaySettings::default(), "opus")
                .unwrap_or_else(|| DEFAULT_MODEL.into()),
            Self::Openai => std::env::var("OPENAI_MODEL")
                .ok()
                .filter(|model| !requires_explicit_model(model))
                .unwrap_or_else(|| DEFAULT_OPENAI_MODEL.into()),
        });
        if model.trim().is_empty() {
            return Err("model must not be empty".into());
        }
        Ok(model)
    }

    pub fn automatic_model(
        self,
        configured: Option<String>,
        fallback: Option<&str>,
    ) -> Result<String, String> {
        self.model(
            configured
                .filter(|model| !requires_explicit_model(model))
                .or_else(|| fallback.map(str::to_owned)),
        )
    }

    pub fn reviewer(
        self,
        requested: Option<&str>,
        settings: &Settings,
        session: &str,
    ) -> Result<Box<dyn ModelClient>, String> {
        let mut model = self.model(requested.map(str::to_owned))?;
        if self == Self::Anthropic && settings.denies_model(&model) {
            model = settings.background_session_model(session)?;
        }
        let api = self.api_for(Some(settings))?;
        let client = self.build_client(
            api,
            model.clone(),
            "high".into(),
            ClientCompaction::Off,
            ThinkingConfig::default(),
            (PromptCache::StaticPrefix, CacheTtl::default(), None),
        );
        Ok(Box::new(noa_code_agent::PlanningClient::new(
            noa_code_agent::FallbackModel { model, client },
            None,
            || false,
        )))
    }

    pub fn api(self) -> Result<Api, String> {
        self.api_for(None)
    }

    pub(crate) fn sdk_connection_info(
        self,
        settings: &Settings,
        api: Option<&Api>,
    ) -> SdkConnectionInfo {
        if self != Self::Anthropic {
            return SdkConnectionInfo::default();
        }
        if let Some(api) = api {
            return api
                .gateway_reader
                .as_ref()
                .and_then(|read| read().ok())
                .map_or_else(
                    || {
                        if api.cloud_gateway.is_some() {
                            SdkConnectionInfo::default()
                        } else {
                            SdkConnectionInfo::anthropic(api.key_source, &api.base)
                        }
                    },
                    |gateway| {
                        if gateway.cloud_gateway.is_some() {
                            SdkConnectionInfo::default()
                        } else {
                            SdkConnectionInfo::anthropic(gateway.key_source, &gateway.base)
                        }
                    },
                );
        }
        let live = settings
            .gateway_settings_source()
            .and_then(|read| read().ok());
        let has_helper = live.as_ref().map_or_else(
            || settings.api_key_helper().is_some(),
            |gateway| gateway.helper.is_some(),
        );
        let config = live.unwrap_or_else(|| settings.gateway_settings());
        if CloudProvider::configured(&config).is_some() {
            return SdkConnectionInfo::default();
        }
        let has_key = anthropic_gateway_key(&config, has_helper, settings.bare())
            .is_ok_and(|key| !key.is_empty());
        SdkConnectionInfo::anthropic(
            SdkKeySource::configured(has_key, has_helper),
            &anthropic_gateway_base(&config),
        )
    }

    pub(crate) fn api_for(self, settings: Option<&Settings>) -> Result<Api, String> {
        if self == Self::Openai {
            return Ok(Api::new(
                crate::credentials::api_key("OPENAI_API_KEY")?,
                std::env::var("OPENAI_BASE_URL")
                    .unwrap_or_else(|_| noa_code_openai::DEFAULT_BASE_URL.into()),
            ));
        }
        let config = settings.map_or_else(GatewaySettings::default, Settings::gateway_settings);
        let mut api = Api::new(String::new(), String::new());
        let terminal = {
            use std::io::IsTerminal;
            std::io::stdin().is_terminal() || std::io::stdout().is_terminal()
        };
        if let Some(error) = proxy_scheme_error(
            |name| match settings {
                Some(settings) if name == DISABLE_PROXY_SCHEME_REPAIR => {
                    settings.model_environment(name)
                }
                Some(settings) => settings.monitor_network_environment(name),
                None => std::env::var(name).ok(),
            },
            terminal,
        ) {
            return Err(error);
        }
        api.network_environment = network_environment_values(settings);
        api.headers_helper = settings.and_then(Settings::custom_headers_helper);
        api.model_caching = settings.map_or_else(
            || Settings::default().model_caching(),
            Settings::model_caching,
        );
        if let Some(settings) = settings {
            crate::runtime::configure_retry(settings);
        }
        if let Some(settings) = settings {
            api.model_behaviors = settings.model_behaviors();
            api.model_overrides = settings.model_overrides().clone();
            api.max_output_tokens = settings.configured_max_output_tokens();
        }
        if let Some(message) = unavailable_background_gateway(&config) {
            api.gateway_reader = Some(Arc::new(move || Err(message.clone())));
        } else {
            let helper = settings.and_then(Settings::api_key_helper);
            let snapshot =
                resolve_anthropic_gateway(&config, helper, settings.is_some_and(Settings::bare))?;
            api.gateway_reader =
                settings.and_then(|settings| live_gateway(settings, config, snapshot.clone()));
            api.apply_gateway(snapshot);
        }
        api.betas = configured_betas(&std::env::var(ANTHROPIC_BETAS).unwrap_or_default(), &[]);
        Ok(api)
    }

    pub(crate) fn configure_request(self, api: &mut Api, settings: &crate::settings::Settings) {
        if self != Self::Anthropic {
            return;
        }
        api.max_output_tokens = settings.configured_max_output_tokens();
        api.advisor_reader = Some(settings.advisor_reader());
        let (initial, fields) = initial_extra_body(settings);
        api.extra_body = fields;
        api.extra_body_reader = live_model_environment(
            settings,
            ANTHROPIC_EXTRA_BODY,
            initial,
            api.extra_body.clone(),
            parse_extra_body,
        );
        self.configure_betas(api, settings);
    }

    fn configure_betas(self, api: &mut Api, settings: &crate::settings::Settings) {
        let initial = settings.model_environment(ANTHROPIC_BETAS);
        api.betas = configured_betas(initial.as_deref().unwrap_or_default(), &settings.flag_betas);
        let flags = settings.flag_betas.clone();
        api.beta_reader = live_model_environment(
            settings,
            ANTHROPIC_BETAS,
            initial,
            api.betas.clone(),
            move |value| configured_betas(value, &flags),
        );
    }

    pub fn client(
        self,
        api: Api,
        model: String,
        effort: String,
        compaction: bool,
    ) -> Box<dyn ModelClient> {
        self.compacting_client(
            api,
            model,
            effort,
            if compaction {
                ClientCompaction::Automatic(None)
            } else {
                ClientCompaction::Off
            },
            ThinkingConfig::default(),
            (CacheTtl::default(), None),
        )
    }

    pub(crate) fn hook_client(self, api: Api, model: String) -> Box<dyn ModelClient> {
        self.hook_client_with_cache(api, model, PromptCache::StaticPrefix)
    }

    pub(crate) fn hook_client_with_cache(
        self,
        api: Api,
        model: String,
        prompt_cache: PromptCache,
    ) -> Box<dyn ModelClient> {
        match self {
            Self::Anthropic => {
                let mut client = api.anthropic_client_for(model);
                client.effort = "low".into();
                client.max_tokens = 16_000;
                Box::new(
                    client
                        .with_prompt_cache(prompt_cache)
                        .with_thinking(ThinkingConfig {
                            mode: noa_code_anthropic::ThinkingMode::Disabled,
                            ..ThinkingConfig::default()
                        }),
                )
            }
            Self::Openai => {
                let mut client = OpenAiClient::new(api.key, api.base, model);
                client.effort = "low".into();
                Box::new(client.with_prompt_cache(prompt_cache))
            }
        }
    }

    pub fn compacting_client(
        self,
        api: Api,
        model: String,
        effort: String,
        compaction: ClientCompaction,
        thinking: ThinkingConfig,
        (cache_ttl, fast): (CacheTtl, Option<FastModeCooldown>),
    ) -> Box<dyn ModelClient> {
        self.build_client(
            api,
            model,
            effort,
            compaction,
            thinking,
            (PromptCache::Conversation, cache_ttl, fast),
        )
    }

    fn build_client(
        self,
        mut api: Api,
        model: String,
        effort: String,
        compaction: ClientCompaction,
        thinking: ThinkingConfig,
        (prompt_cache, cache_ttl, fast): (PromptCache, CacheTtl, Option<FastModeCooldown>),
    ) -> Box<dyn ModelClient> {
        match self {
            Self::Anthropic => {
                let advisor = api.advisor_model.take();
                let reader = api.advisor_reader.take();
                let availability = api.advisor_availability.clone();
                let mut client =
                    api.anthropic_client_for(model)
                        .with_advisor(advisor, reader, availability);
                client.effort = effort;
                match compaction {
                    ClientCompaction::Off => {}
                    ClientCompaction::Automatic(None) => client.compaction = true,
                    ClientCompaction::Automatic(Some(trigger)) => {
                        client = client.with_compaction_trigger(trigger);
                    }
                    ClientCompaction::Local(trigger) => {
                        client = client.with_local_compaction_trigger(trigger);
                    }
                    ClientCompaction::OnOverflow => {
                        client = client.with_overflow_compaction();
                    }
                }
                Box::new(
                    client
                        .with_prompt_cache(prompt_cache)
                        .with_cache_ttl(cache_ttl)
                        .with_fast_mode(fast)
                        .with_thinking(thinking),
                )
            }
            Self::Openai => {
                let mut client =
                    OpenAiClient::new(api.key, api.base, model).with_turn_effort(api.turn_effort);
                client.effort = effort;
                client.compaction = matches!(compaction, ClientCompaction::Automatic(_));
                Box::new(client.with_prompt_cache(prompt_cache))
            }
        }
    }
}

#[cfg(test)]
mod tests;
