use async_trait::async_trait;
use noa_code_core::{
    AdvisorPairing, LocalCompaction, ModelClient, ModelError, ModelUpdate, Request, Response,
    TokenUsage, ToolSearchCatalog, TurnEffort,
};

use crate::client::{AnthropicClient, CacheTtl};
use crate::{RequestClass, pending_advisor_model};

impl AnthropicClient {
    pub(crate) fn local_compaction_client(&self) -> AnthropicClient {
        let mut client = self.clone();
        client.request_class = RequestClass::Compaction;
        client.compaction = false;
        client.local_compaction = false;
        client
    }
}

#[async_trait]
impl ModelClient for AnthropicClient {
    fn request_effort(&self) -> Option<String> {
        self.effort_override().or_else(|| Some(self.effort.clone()))
    }

    fn with_fork_effort(&self, base: &str, effort: TurnEffort) -> Option<Box<dyn ModelClient>> {
        let mut client = self.clone().with_turn_effort(Some(effort));
        client.effort = base.into();
        client.advisor_availability = self.advisor_availability.new_conversation();
        Some(Box::new(client))
    }

    fn advisor_pairing(&self) -> Option<AdvisorPairing> {
        Some(self.advisor_availability.pairing().clone())
    }

    fn for_prompt_suggestion(&self) -> Option<Box<dyn ModelClient>> {
        if self.cache_ttl == CacheTtl::Disabled {
            return None;
        }
        let mut client = self.clone();
        client.request_class = RequestClass::Auxiliary;
        client.advisor_availability = self.advisor_availability.new_conversation();
        if self.advisor_availability.pairing_rejected() {
            client.advisor_availability.reject_pairing(0);
        }
        let reference = self.model_behavior.reference_model(self.wire_model());
        let thinking = self
            .thinking
            .api_value(reference, self.max_tokens, &self.model_behavior);
        let budget = thinking
            .and_then(|thinking| thinking["budget_tokens"].as_u64())
            .and_then(|tokens| u32::try_from(tokens).ok())
            .unwrap_or_default();
        client.max_tokens = self.max_tokens.min(budget.saturating_add(256));
        client.effort = self
            .effort_override()
            .unwrap_or_else(|| self.effort.clone());
        client.turn_effort = None;
        client.compaction = false;
        client.local_compaction = false;
        Some(Box::new(client))
    }

    fn client_for_local_compaction(&self) -> Option<LocalCompaction> {
        (self.compaction || self.local_compaction).then(|| {
            let client = self.local_compaction_client();
            LocalCompaction {
                trigger: self
                    .compaction_trigger
                    .or(self.compaction.then_some(150_000))
                    .map(u64::from),
                client: Box::new(client),
            }
        })
    }

    fn requires_local_compaction(&self) -> bool {
        self.local_compaction && self.compaction_trigger.is_some()
    }

    async fn count_input_tokens(&self, request: &Request<'_>) -> Result<Option<u64>, ModelError> {
        self.gateway_snapshot(pending_advisor_model(request.messages))?
            .count_request_tokens(request, None)
            .await
    }

    async fn count_input_tokens_with_tool_search(
        &self,
        request: &Request<'_>,
        catalog: ToolSearchCatalog<'_>,
    ) -> Result<Option<u64>, ModelError> {
        self.gateway_snapshot(pending_advisor_model(request.messages))?
            .count_request_tokens(request, Some(catalog))
            .await
    }

    async fn send(
        &self,
        request: &Request<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError> {
        self.send_with_usage(request, on_text)
            .await
            .map(|(response, _)| response)
    }

    async fn send_with_usage(
        &self,
        request: &Request<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        self.stream_with_updates(request, None, &mut |update| {
            if let ModelUpdate::Text(text) = update {
                on_text(text);
            }
        })
        .await
    }

    async fn send_with_tool_search(
        &self,
        request: &Request<'_>,
        catalog: ToolSearchCatalog<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        self.stream_with_updates(request, Some(catalog), &mut |update| {
            if let ModelUpdate::Text(text) = update {
                on_text(text);
            }
        })
        .await
    }

    async fn stream_with_updates(
        &self,
        request: &Request<'_>,
        catalog: Option<ToolSearchCatalog<'_>>,
        on_update: &mut (dyn for<'a> FnMut(ModelUpdate<'a>) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        self.gateway_snapshot(pending_advisor_model(request.messages))?
            .stream_response(request, catalog, on_update)
            .await
    }
}
