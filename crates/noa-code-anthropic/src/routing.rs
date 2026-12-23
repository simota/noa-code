use crate::client::AnthropicClient;
use crate::{CloudGateway, CloudGatewayProtocol, Connection, strip_extended_context_suffix};

impl AnthropicClient {
    pub(crate) fn google_adc_provider(&self) -> Option<&'static str> {
        match self.cloud_gateway.as_ref().map(CloudGateway::protocol) {
            Some(CloudGatewayProtocol::Vertex { .. }) => Some("Vertex AI"),
            Some(CloudGatewayProtocol::ClaudeGoogleCloud { .. }) => {
                Some("Claude Platform on Google Cloud")
            }
            _ => None,
        }
    }

    pub(crate) fn uses_foundry_gateway(&self) -> bool {
        matches!(
            self.cloud_gateway.as_ref().map(CloudGateway::protocol),
            Some(CloudGatewayProtocol::Foundry { .. })
        )
    }

    pub(crate) fn probes_replayed_thinking(&self) -> bool {
        !self.features.skip_replayed_thinking_probe && self.connection() != Connection::Direct
    }

    pub(crate) fn streams_tool_inputs(&self) -> bool {
        self.features
            .fine_grained_tool_streaming
            .unwrap_or_else(|| {
                self.cloud_gateway.as_ref().map_or_else(
                    || self.connection() == Connection::Direct,
                    |gateway| !gateway.is_proxied(),
                )
            })
    }

    pub(crate) fn wire_model(&self) -> &str {
        strip_extended_context_suffix(&self.model).unwrap_or(&self.model)
    }

    pub(crate) fn advisor_endpoint(&self) -> &str {
        self.cloud_gateway
            .as_ref()
            .map_or(self.base_url.as_str(), |gateway| {
                gateway.base_url().as_str()
            })
            .trim_end_matches('/')
    }

    pub(crate) fn uses_bedrock_gateway(&self) -> bool {
        self.cloud_gateway
            .as_ref()
            .is_some_and(CloudGateway::is_bedrock)
    }

    pub(crate) fn uses_bedrock_invoke(&self) -> bool {
        self.uses_bedrock_gateway() && !self.uses_mantle_gateway()
    }

    pub(crate) fn uses_mantle_gateway(&self) -> bool {
        self.cloud_gateway
            .as_ref()
            .is_some_and(|gateway| gateway.uses_mantle(self.wire_model()))
    }

    pub(crate) fn sends_gateway_hints(&self) -> bool {
        self.gateway_hints
            .unwrap_or_else(|| self.connection() == Connection::Direct)
    }

    pub(crate) fn connection(&self) -> Connection {
        match self.cloud_gateway.as_ref().map(CloudGateway::protocol) {
            None => {
                if reqwest::Url::parse(&self.base_url).is_ok_and(|url| {
                    url.host_str()
                        .is_some_and(|host| host.trim_end_matches('.') == "api.anthropic.com")
                }) {
                    Connection::Direct
                } else {
                    Connection::Gateway
                }
            }
            Some(CloudGatewayProtocol::ClaudeAws { custom_base, .. }) => {
                if *custom_base {
                    Connection::Gateway
                } else {
                    Connection::ClaudeAws
                }
            }
            Some(CloudGatewayProtocol::Bedrock) => Connection::Bedrock,
            Some(_) => Connection::OtherCloud,
        }
    }
}
