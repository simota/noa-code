use std::borrow::Cow;
use std::sync::Arc;

use noa_code_core::ModelError;

use crate::auth::ApiKeySource;
use crate::client::AnthropicClient;
use crate::model_availability::ModelAvailability;
use crate::{AwsCredentialProvider, CloudGateway, GatewayUsage, GatewayUsageStatus, rate_limits};

pub struct GatewayConnection {
    pub base_url: String,
    pub cloud_gateway: Option<CloudGateway>,
    pub api_key: String,
    pub custom_headers: String,
    pub auth_token: String,
    pub api_key_source: Option<Arc<dyn ApiKeySource>>,
    pub aws_credentials: Option<Arc<AwsCredentialProvider>>,
    pub model_availability: ModelAvailability,
}

pub type GatewayReader = Arc<dyn Fn() -> Result<GatewayConnection, ModelError> + Send + Sync>;

impl AnthropicClient {
    pub async fn gateway_usage(&self) -> Option<GatewayUsage> {
        match self.gateway_usage_status().await {
            GatewayUsageStatus::Current(usage) => Some(usage),
            _ => None,
        }
    }

    pub async fn gateway_usage_status(&self) -> GatewayUsageStatus {
        let Ok(client) = self.gateway_snapshot(None) else {
            return GatewayUsageStatus::Unsupported;
        };
        if client.cloud_gateway.is_some() {
            return GatewayUsageStatus::Unsupported;
        }
        let endpoint = client
            .request_headers(false, None)
            .ok()
            .and_then(|headers| rate_limits::SpendEndpoint::new(&client.base_url, &headers.values));
        match endpoint {
            Some(endpoint) => endpoint.account_usage(client.rate_limits.as_ref()).await,
            None => GatewayUsageStatus::Unsupported,
        }
    }

    pub(crate) fn gateway_snapshot(
        &self,
        pending_advisor: Option<&str>,
    ) -> Result<Cow<'_, Self>, ModelError> {
        if self.gateway_reader.is_none()
            && self.advisor_reader.is_none()
            && pending_advisor.is_none()
        {
            return Ok(Cow::Borrowed(self));
        }
        let mut snapshot = self.clone();
        if let Some(read) = snapshot.gateway_reader.take() {
            let connection = read()?;
            snapshot.base_url = connection.base_url;
            snapshot.cloud_gateway = connection.cloud_gateway;
            snapshot.api_key = connection.api_key;
            snapshot.custom_headers = connection.custom_headers;
            snapshot.auth_token = connection.auth_token;
            snapshot.api_key_source = connection.api_key_source;
            snapshot.aws_credentials = connection.aws_credentials;
            snapshot.model_availability = connection.model_availability;
        }
        if let Some(read) = snapshot.advisor_reader.take() {
            snapshot.advisor_model = read(pending_advisor);
        } else if let Some(model) = pending_advisor
            && snapshot.advisor_model.is_some()
        {
            snapshot.advisor_model = Some(model.to_owned());
        }
        Ok(Cow::Owned(snapshot))
    }
}
