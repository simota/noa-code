use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::{AdvisorPairing, ModelError, Request, Response, TokenUsage, ToolSearchCatalog};

pub struct LocalCompaction {
    pub trigger: Option<u64>,
    pub client: Box<dyn ModelClient>,
}

pub type TurnEffort = Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

pub enum ModelUpdate<'a> {
    Text(&'a str),
    ToolCall {
        name: &'a str,
    },
    ServerTool {
        model: Option<&'a str>,
        block: &'a Value,
    },
}

#[async_trait]
pub trait ModelClient: Send + Sync {
    fn shared_client(&self) -> Option<Arc<dyn ModelClient>> {
        None
    }

    fn selected_for_request(&self) -> Option<(&str, &dyn ModelClient)> {
        None
    }

    fn request_effort(&self) -> Option<String> {
        None
    }

    fn with_fork_effort(&self, _base: &str, _effort: TurnEffort) -> Option<Box<dyn ModelClient>> {
        None
    }

    fn advisor_pairing(&self) -> Option<AdvisorPairing> {
        None
    }

    fn for_prompt_suggestion(&self) -> Option<Box<dyn ModelClient>> {
        None
    }

    fn client_for_local_compaction(&self) -> Option<LocalCompaction> {
        None
    }

    fn requires_local_compaction(&self) -> bool {
        false
    }

    async fn count_input_tokens(&self, _: &Request<'_>) -> Result<Option<u64>, ModelError> {
        Ok(None)
    }

    async fn count_input_tokens_with_tool_search(
        &self,
        request: &Request<'_>,
        _catalog: ToolSearchCatalog<'_>,
    ) -> Result<Option<u64>, ModelError> {
        self.count_input_tokens(request).await
    }

    async fn send(
        &self,
        request: &Request<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError>;

    async fn send_with_usage(
        &self,
        request: &Request<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        let response = self.send(request, on_text).await?;
        let usage = TokenUsage {
            cache_read_input_tokens: response.cached_input_tokens,
            ..TokenUsage::default()
        };
        Ok((response, usage))
    }

    async fn send_with_tool_search(
        &self,
        request: &Request<'_>,
        _catalog: ToolSearchCatalog<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        self.send_with_usage(request, on_text).await
    }

    async fn stream_with_updates(
        &self,
        request: &Request<'_>,
        catalog: Option<ToolSearchCatalog<'_>>,
        on_update: &mut (dyn for<'a> FnMut(ModelUpdate<'a>) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        let mut text = |text: &str| on_update(ModelUpdate::Text(text));
        match catalog {
            Some(catalog) => {
                self.send_with_tool_search(request, catalog, &mut text)
                    .await
            }
            None => self.send_with_usage(request, &mut text).await,
        }
    }
}

#[async_trait]
impl ModelClient for Arc<dyn ModelClient> {
    fn shared_client(&self) -> Option<Arc<dyn ModelClient>> {
        Some(self.clone())
    }

    fn selected_for_request(&self) -> Option<(&str, &dyn ModelClient)> {
        self.as_ref().selected_for_request()
    }

    fn request_effort(&self) -> Option<String> {
        self.as_ref().request_effort()
    }

    fn with_fork_effort(&self, base: &str, effort: TurnEffort) -> Option<Box<dyn ModelClient>> {
        self.as_ref().with_fork_effort(base, effort)
    }

    fn advisor_pairing(&self) -> Option<AdvisorPairing> {
        self.as_ref().advisor_pairing()
    }

    fn for_prompt_suggestion(&self) -> Option<Box<dyn ModelClient>> {
        self.as_ref().for_prompt_suggestion()
    }

    fn client_for_local_compaction(&self) -> Option<LocalCompaction> {
        self.as_ref().client_for_local_compaction()
    }

    fn requires_local_compaction(&self) -> bool {
        self.as_ref().requires_local_compaction()
    }

    async fn count_input_tokens(&self, request: &Request<'_>) -> Result<Option<u64>, ModelError> {
        self.as_ref().count_input_tokens(request).await
    }

    async fn count_input_tokens_with_tool_search(
        &self,
        request: &Request<'_>,
        catalog: ToolSearchCatalog<'_>,
    ) -> Result<Option<u64>, ModelError> {
        self.as_ref()
            .count_input_tokens_with_tool_search(request, catalog)
            .await
    }

    async fn send(
        &self,
        request: &Request<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError> {
        self.as_ref().send(request, on_text).await
    }

    async fn send_with_usage(
        &self,
        request: &Request<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        self.as_ref().send_with_usage(request, on_text).await
    }

    async fn send_with_tool_search(
        &self,
        request: &Request<'_>,
        catalog: ToolSearchCatalog<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        self.as_ref()
            .send_with_tool_search(request, catalog, on_text)
            .await
    }

    async fn stream_with_updates(
        &self,
        request: &Request<'_>,
        catalog: Option<ToolSearchCatalog<'_>>,
        on_update: &mut (dyn for<'a> FnMut(ModelUpdate<'a>) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        self.as_ref()
            .stream_with_updates(request, catalog, on_update)
            .await
    }
}
