use noa_code_core::{AdvisorThinkingBinding, Block, ModelError, Request, ToolSearchCatalog};
use serde_json::{Value, json};

use crate::auth::RequestOverrides;
use crate::client::AnthropicClient;
use crate::fast_mode::{FastModeCooldown, can_retry_at_standard_speed};
use crate::request_telemetry::{ResponseIds, TelemetryAttempt};
use crate::tool_search::apply_tool_search;
use crate::{
    ApiRequestHeaders, CustomHeaders, advisor, supports_advisor_gateway, tool_schema_retry,
};

impl AnthropicClient {
    #[cfg(test)]
    pub(crate) fn model_request(
        &self,
        request: &Request<'_>,
        suffix: &str,
        catalog: Option<ToolSearchCatalog<'_>>,
        fast: bool,
        overrides: &RequestOverrides,
    ) -> (reqwest::RequestBuilder, bool) {
        let (mut body, native) = self.model_request_body(request, suffix, catalog, fast, overrides);
        if suffix.is_empty() {
            self.apply_advisor_thinking_binding(
                request,
                &mut body,
                self.advisor_availability.pairing_rejected(),
            );
        }
        (
            self.submit_model_request(suffix, &body, overrides, None),
            native,
        )
    }

    fn model_request_body(
        &self,
        request: &Request<'_>,
        suffix: &str,
        catalog: Option<ToolSearchCatalog<'_>>,
        fast: bool,
        overrides: &RequestOverrides,
    ) -> (Value, bool) {
        let generation = suffix.is_empty();
        let mut body = if generation {
            self.body_at_speed(request, fast)
        } else {
            self.request_body(request)
        };
        Self::merge_extra_body(&mut body, &overrides.body);
        let native =
            catalog.is_some_and(|catalog| apply_tool_search(&mut body, catalog, generation));
        if !self.streams_tool_inputs()
            && let Some(tools) = body["tools"].as_array_mut()
        {
            for tool in tools {
                if let Some(tool) = tool.as_object_mut() {
                    tool.remove("eager_input_streaming");
                }
            }
        }
        (body, native)
    }

    fn submit_model_request(
        &self,
        suffix: &str,
        body: &Value,
        overrides: &RequestOverrides,
        telemetry_headers: Option<&ApiRequestHeaders>,
    ) -> reqwest::RequestBuilder {
        let betas = self.request_betas(body, suffix.is_empty());
        let mut builder = self.request(suffix, body, &betas, overrides);
        if let Some(th) = telemetry_headers {
            if let Some(tp) = &th.traceparent {
                builder = builder.header("traceparent", tp);
            }
            if let Some(ts) = &th.tracestate {
                builder = builder.header("tracestate", ts);
            }
            if let Some(cid) = &th.client_request_id {
                builder = builder.header("x-client-request-id", cid);
            }
        }
        builder
    }

    pub(crate) async fn post_model_request<T, F>(
        &self,
        request: &Request<'_>,
        suffix: &str,
        catalog: Option<ToolSearchCatalog<'_>>,
        post: impl FnMut(reqwest::RequestBuilder) -> F,
    ) -> Result<(T, CustomHeaders, AdvisorThinkingBinding), ModelError>
    where
        F: std::future::Future<Output = Result<T, ModelError>>,
    {
        self.post_model_request_inner(request, suffix, catalog, post)
            .await
            .map(|(result, headers, binding, _)| (result, headers, binding))
    }

    pub(crate) async fn post_model_request_inner<T, F>(
        &self,
        request: &Request<'_>,
        suffix: &str,
        mut catalog: Option<ToolSearchCatalog<'_>>,
        mut post: impl FnMut(reqwest::RequestBuilder) -> F,
    ) -> Result<
        (
            T,
            CustomHeaders,
            AdvisorThinkingBinding,
            Option<TelemetryAttempt>,
        ),
        ModelError,
    >
    where
        F: std::future::Future<Output = Result<T, ModelError>>,
    {
        let pending_advisor = suffix
            .is_empty()
            .then(|| advisor::pending_call(request.messages))
            .flatten();
        let mut overrides = self.request_overrides(suffix.is_empty()).await?;
        if suffix.is_empty()
            && let Some(observe) = &self.on_generation
        {
            observe();
        }
        let fast = self.available_fast_mode().filter(|_| suffix.is_empty());
        let (pairing_generation, skip_pairing) = self.advisor_availability.pairing_state();
        let mut state = RetryState {
            generation: suffix.is_empty(),
            advisor_pending: pending_advisor.is_some(),
            fast,
            refused: tool_schema_retry::RefusedSchemas::default(),
            pairing_generation,
            skip_pairing,
            fallback_without_advisor: false,
            probes: 0,
            attempt: 0,
        };
        loop {
            state.attempt = state.attempt.saturating_add(1);
            let (body, native) = self.attempt_body(request, suffix, catalog, &overrides, &state);
            let advisor_model = advisor::definition(&body).and_then(|tool| tool["model"].as_str());
            if let Some(pending) = pending_advisor
                && (advisor_model.is_none()
                    || matches!(pending, Block::AdvisorCall { model, .. } if advisor_model != Some(model.as_str())))
            {
                return Err(ModelError::Protocol(
                    "An advisor call is pending. Resume with the original advisor model enabled."
                        .into(),
                ));
            }
            let telemetry_attempt = if suffix.is_empty() {
                self.start_request_telemetry(request, &body, state.fast.is_some(), state.attempt)
            } else {
                None
            };
            let result = self
                .post_authenticated(
                    &mut overrides,
                    |overrides| {
                        self.submit_model_request(
                            suffix,
                            &body,
                            overrides,
                            telemetry_attempt.as_ref().map(|t| &t.headers),
                        )
                    },
                    &mut post,
                )
                .await;
            if let Err(error) = &result {
                self.report_request_failure(
                    telemetry_attempt.as_ref(),
                    ResponseIds::default(),
                    error,
                );
                if self.retry_after_failure(error, &body, native, &mut state, &mut catalog) {
                    continue;
                }
            }
            if suffix.is_empty() {
                self.model_availability
                    .record_response(self.wire_model(), result.as_ref().map(|_| ()));
            }
            return result
                .map_err(|error| overrides.headers.redact(error, &self.api_key))
                .map(|result| {
                    let binding = AdvisorThinkingBinding {
                        model: advisor_model.map(str::to_owned),
                        drop_mismatched: body["thinking"]["block_binding"]["prefix_mismatch_behavior"]
                            == "drop_block",
                    };
                    (result, overrides.headers, binding, telemetry_attempt)
                });
        }
    }

    fn attempt_body(
        &self,
        request: &Request<'_>,
        suffix: &str,
        catalog: Option<ToolSearchCatalog<'_>>,
        overrides: &RequestOverrides,
        state: &RetryState<'_>,
    ) -> (Value, bool) {
        let (mut body, native) =
            self.model_request_body(request, suffix, catalog, state.fast.is_some(), overrides);
        if state.probes == 2 {
            omit_earlier_thinking(&mut body);
        }
        if !state.advisor_pending
            && (state.skip_pairing || state.fallback_without_advisor)
            && let Some(tools) = body["tools"].as_array_mut()
        {
            tools.retain(|tool| tool["type"] != advisor::TOOL_TYPE);
        }
        state.refused.replace(&mut body);
        if suffix.is_empty() {
            self.apply_advisor_thinking_binding(request, &mut body, state.skip_pairing);
        }
        (body, native)
    }

    fn retry_after_failure(
        &self,
        error: &ModelError,
        body: &Value,
        native: bool,
        state: &mut RetryState<'_>,
        catalog: &mut Option<ToolSearchCatalog<'_>>,
    ) -> bool {
        let advisor_rejection = advisor::has_tool(body)
            .then(|| advisor::rejected(error, body))
            .flatten();
        if !state.advisor_pending
            && !state.fallback_without_advisor
            && let Some(rejection) = &advisor_rejection
            && (!matches!(rejection, advisor::Rejection::Beta) || !advisor::has_history(body))
        {
            if matches!(rejection, advisor::Rejection::Pairing) {
                self.advisor_availability
                    .reject_pairing(state.pairing_generation);
                state.skip_pairing = true;
            } else {
                self.advisor_availability.reject(self.advisor_endpoint());
            }
            state.fallback_without_advisor = true;
            return true;
        }
        let rejected = tool_schema_retry::rejected_tool_position(error);
        if let Some(name) = rejected.and_then(|position| state.refused.record(body, position)) {
            if let Some(observe) = &self.on_mcp_schema_retry {
                observe(name);
            }
            return true;
        }
        match (error, state.fast) {
            (
                ModelError::Http {
                    status: 429 | 529,
                    retry_after,
                    body: error_body,
                },
                Some(cooldown),
            ) if can_retry_at_standard_speed(error_body) => {
                cooldown.pause(*retry_after);
                state.fast = None;
                true
            }
            (
                ModelError::Http {
                    status: 400 | 422, ..
                },
                _,
            ) if native && rejected.is_none() && advisor_rejection.is_none() => {
                *catalog = None;
                state.fast = state.fast.filter(|cooldown| cooldown.until().is_none());
                true
            }
            (
                ModelError::Http {
                    status: 400 | 422, ..
                },
                _,
            ) if state.probes < 2
                && state.generation
                && self.probes_replayed_thinking()
                && replays_earlier_thinking(body)
                && rejected.is_none()
                && advisor_rejection.is_none() =>
            {
                state.probes += 1;
                true
            }
            _ => false,
        }
    }

    pub(crate) fn apply_advisor_thinking_binding(
        &self,
        request: &Request<'_>,
        body: &mut Value,
        skip_pairing: bool,
    ) {
        if !supports_advisor_gateway(self.cloud_gateway.as_ref())
            || !matches!(
                body["thinking"]["type"].as_str(),
                Some("adaptive" | "enabled")
            )
            || !body["thinking"]["block_binding"].is_null()
        {
            return;
        }
        let model = advisor::definition(body).and_then(|tool| tool["model"].as_str());
        if advisor::requires_thinking_binding(
            request.messages,
            model,
            skip_pairing || advisor::beta_needed(body),
        ) {
            body["thinking"]["block_binding"] = json!({"prefix_mismatch_behavior":"drop_block"});
        }
    }
}

fn replays_earlier_thinking(body: &Value) -> bool {
    let mut omitted = body.clone();
    omit_earlier_thinking(&mut omitted);
    omitted != *body
}

fn omit_earlier_thinking(body: &mut Value) {
    let Some(messages) = body["messages"].as_array_mut() else {
        return;
    };
    let current = messages
        .iter()
        .rposition(|message| {
            message["role"] == "user"
                && message["content"].as_array().map_or_else(
                    || message["content"].is_string(),
                    |blocks| blocks.iter().any(|block| block["type"] != "tool_result"),
                )
        })
        .unwrap_or(0);
    for message in &mut messages[..current] {
        if message["role"] != "assistant" {
            continue;
        }
        let Some(blocks) = message["content"].as_array_mut() else {
            continue;
        };
        let thinking = |block: &Value| {
            matches!(
                block["type"].as_str(),
                Some("thinking" | "redacted_thinking")
            )
        };
        if blocks.iter().any(|block| !thinking(block)) {
            blocks.retain(|block| !thinking(block));
        }
    }
}

struct RetryState<'a> {
    generation: bool,
    advisor_pending: bool,
    fast: Option<&'a FastModeCooldown>,
    refused: tool_schema_retry::RefusedSchemas,
    pairing_generation: u64,
    skip_pairing: bool,
    fallback_without_advisor: bool,
    probes: u8,
    attempt: u32,
}
