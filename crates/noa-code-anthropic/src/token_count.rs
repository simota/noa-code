use noa_code_core::{ModelError, Request, ToolSearchCatalog};
use serde_json::Value;

use crate::client::AnthropicClient;

impl AnthropicClient {
    pub(crate) async fn count_request_tokens(
        &self,
        request: &Request<'_>,
        catalog: Option<ToolSearchCatalog<'_>>,
    ) -> Result<Option<u64>, ModelError> {
        let limit = self.non_streaming_limit();
        let (body, headers) = tokio::time::timeout(limit, async {
            let (response, headers, _) = self
                .post_model_request(request, "/count_tokens", catalog, |builder| {
                    self.post(builder, None)
                })
                .await?;
            Ok::<_, ModelError>((response.json::<Value>().await, headers))
        })
        .await
        .map_err(|_| self.non_streaming_stalled(limit))??;
        let body: Value = body.map_err(|error| {
            if error.is_decode() {
                ModelError::Protocol("invalid token count response".into())
            } else {
                headers.redact(ModelError::Transport(error.to_string()), &self.api_key)
            }
        })?;
        let field = if self.uses_bedrock_invoke() {
            "inputTokens"
        } else {
            "input_tokens"
        };
        body[field].as_u64().map(Some).ok_or_else(|| {
            ModelError::Protocol("missing input_tokens in token count response".into())
        })
    }
}
