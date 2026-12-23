use std::future::Future;

use noa_code_core::ModelError;
use serde_json::{Value, json};

use crate::auth::RequestOverrides;
use crate::client::AnthropicClient;
use crate::strip_extended_context_suffix;

impl AnthropicClient {
    pub(crate) fn model_confirmation_request(
        &self,
        overrides: &RequestOverrides,
    ) -> reqwest::RequestBuilder {
        let body = json!({
            "model": self.wire_model(),
            "max_tokens": 1,
            "messages": [{"role": "user", "content": "hi"}],
        });
        let beta = if strip_extended_context_suffix(&self.model).is_some() {
            "context-1m-2025-08-07"
        } else {
            ""
        };
        self.request("?beta=true", &body, beta, overrides)
    }

    pub async fn confirm_model(&self) -> Result<(), ModelError> {
        let client = self.gateway_snapshot(None)?;
        client
            .confirm_model_using(|request| async {
                let response = client.post(request, None).await?;
                response.json::<Value>().await.map(|_| ()).map_err(|error| {
                    if error.is_decode() {
                        ModelError::Protocol("invalid model confirmation response".into())
                    } else {
                        ModelError::Transport(error.to_string())
                    }
                })
            })
            .await
    }

    pub(crate) async fn confirm_model_using<F>(
        &self,
        send: impl FnMut(reqwest::RequestBuilder) -> F,
    ) -> Result<(), ModelError>
    where
        F: Future<Output = Result<(), ModelError>>,
    {
        if self.model_availability.confirmed(&self.model) {
            return Ok(());
        }
        let mut overrides = self.request_overrides(false).await?;
        let result = self
            .post_authenticated(
                &mut overrides,
                |overrides| self.model_confirmation_request(overrides),
                send,
            )
            .await;
        if result.is_ok() {
            self.model_availability.record_response(&self.model, Ok(()));
        }
        result.map_err(|error| overrides.headers.redact(error, &self.api_key))
    }
}
