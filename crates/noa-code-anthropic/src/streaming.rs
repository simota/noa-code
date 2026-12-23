use std::time::Duration;

use futures_util::StreamExt;
use noa_code_core::sse::SseDecoder;
use noa_code_core::{ModelError, ModelUpdate, Request, Response, TokenUsage, ToolSearchCatalog};
use serde_json::Value;

use crate::client::AnthropicClient;
use crate::request_telemetry::ResponseIds;
use crate::stream::Accumulator;
use crate::{
    CustomHeaders, RateLimitTracker, advisor, bedrock_stream, stream, supports_advisor_gateway,
    timeouts, web,
};

impl AnthropicClient {
    pub(crate) async fn stream_response(
        &self,
        request: &Request<'_>,
        catalog: Option<ToolSearchCatalog<'_>>,
        on_update: &mut (dyn for<'a> FnMut(ModelUpdate<'a>) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        let generation = self.rate_limits.as_ref().map(RateLimitTracker::generation);
        let ((response, timeouts, sent), headers, binding, telemetry_attempt) = self
            .post_model_request_inner(request, "", catalog, |builder| {
                self.post_with_timeouts(builder, generation, true)
            })
            .await?;
        let request_id = response
            .headers()
            .get("request-id")
            .or_else(|| response.headers().get("x-amzn-requestid"))
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let traceresponse = response
            .headers()
            .get("traceresponse")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let ids = ResponseIds {
            request_id: request_id.as_deref(),
            traceresponse: traceresponse.as_deref(),
        };
        let binary = if self.uses_bedrock_invoke() {
            match self.bedrock_event_stream(
                response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .map(|value| value.to_str().unwrap_or("?")),
            ) {
                Ok(binary) => binary,
                Err(error) => {
                    self.report_request_failure(telemetry_attempt.as_ref(), ids, &error);
                    return Err(error);
                }
            }
        } else {
            false
        };
        let search_pricing = web::web_search_pricing(response.url());
        let streamed = self
            .read_stream_as(
                binary,
                response.bytes_stream(),
                headers,
                binding.model.as_deref(),
                timeouts::StreamClock::new(timeouts, sent),
                on_update,
            )
            .await;
        let ((mut reply, mut usage, metadata), binding, search_pricing) = match streamed {
            Ok((reply, usage, metadata)) => {
                ((reply, usage, Some(metadata)), binding, search_pricing)
            }
            Err(ModelError::Transport(_)) if !self.skip_nonstreaming_fallback => {
                match self.non_streaming_reply(request, catalog, on_update).await {
                    Ok(((reply, usage), binding, search_pricing)) => {
                        ((reply, usage, None), binding, search_pricing)
                    }
                    Err(error) => {
                        self.report_request_failure(telemetry_attempt.as_ref(), ids, &error);
                        return Err(error);
                    }
                }
            }
            Err(error) => {
                self.report_request_failure(telemetry_attempt.as_ref(), ids, &error);
                return Err(error);
            }
        };
        if let Some(model) = &binding.model {
            advisor::bind_pending_calls(&mut reply.blocks, model);
        }
        if supports_advisor_gateway(self.cloud_gateway.as_ref()) {
            advisor::record_thinking_binding(&mut reply.blocks, binding);
        }
        usage.web_search_pricing = usage
            .web_search_requests
            .filter(|count| *count > 0)
            .and(search_pricing);
        self.report_request_success(
            telemetry_attempt.as_ref(),
            ids,
            &reply,
            &usage,
            metadata.as_ref(),
        );
        Ok((reply, usage))
    }

    async fn non_streaming_reply(
        &self,
        request: &Request<'_>,
        catalog: Option<ToolSearchCatalog<'_>>,
        on_update: &mut (dyn for<'a> FnMut(ModelUpdate<'a>) + Send),
    ) -> Result<
        (
            (Response, TokenUsage),
            noa_code_core::AdvisorThinkingBinding,
            Option<noa_code_core::WebSearchPricing>,
        ),
        ModelError,
    > {
        let mut client = self.clone();
        client.non_streaming = true;
        client.telemetry = None;
        let generation = self.rate_limits.as_ref().map(RateLimitTracker::generation);
        let limit = self.non_streaming_limit();
        let mut retries = self.nonstreaming_timeout_retries;
        loop {
            let attempt = async {
                let (response, headers, binding) = client
                    .post_model_request(request, "", catalog, |builder| {
                        client.post(builder, generation)
                    })
                    .await?;
                let pricing = web::web_search_pricing(response.url());
                let message: Value = response.json().await.map_err(|error| {
                    headers.redact(ModelError::Transport(error.to_string()), &client.api_key)
                })?;
                let reply = stream::replay_message(&message, binding.model.as_deref(), on_update)?;
                Ok((reply, binding, pricing))
            };
            match tokio::time::timeout(limit, attempt).await {
                Ok(result) => return result,
                Err(_) if retries > 0 => retries -= 1,
                Err(_) => return Err(self.non_streaming_stalled(limit)),
            }
        }
    }

    pub(crate) fn bedrock_event_stream(
        &self,
        content_type: Option<&str>,
    ) -> Result<bool, ModelError> {
        let media = content_type
            .and_then(|value| value.split(';').next())
            .map_or("", str::trim);
        if media.is_empty() {
            return Ok(!self.features.header_less_bedrock_as_sse);
        }
        if media.eq_ignore_ascii_case("application/vnd.amazon.eventstream") {
            return Ok(true);
        }
        if self.features.skip_bedrock_content_type_guard {
            return Ok(!media.eq_ignore_ascii_case("text/event-stream"));
        }
        Err(ModelError::Protocol(format!(
            "Bedrock streaming response has content-type {media}, expected application/vnd.amazon.eventstream. A gateway or proxy is transforming the response."
        )))
    }

    #[cfg(test)]
    pub(crate) async fn read_model_stream<B: AsRef<[u8]>>(
        &self,
        bytes: impl futures_util::Stream<Item = Result<B, reqwest::Error>>,
        headers: CustomHeaders,
        advisor_model: Option<&str>,
        clock: timeouts::StreamClock,
        on_update: &mut (dyn for<'a> FnMut(ModelUpdate<'a>) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        self.read_stream_as(
            self.uses_bedrock_invoke(),
            bytes,
            headers,
            advisor_model,
            clock,
            on_update,
        )
        .await
        .map(|(response, usage, _)| (response, usage))
    }

    async fn read_stream_as<B: AsRef<[u8]>>(
        &self,
        bedrock: bool,
        bytes: impl futures_util::Stream<Item = Result<B, reqwest::Error>>,
        headers: CustomHeaders,
        advisor_model: Option<&str>,
        mut clock: timeouts::StreamClock,
        on_update: &mut (dyn for<'a> FnMut(ModelUpdate<'a>) + Send),
    ) -> Result<(Response, TokenUsage, stream::StreamMetadata), ModelError> {
        let mut bytes = std::pin::pin!(bytes);
        let mut decoder = SseDecoder::default();
        let mut bedrock_decoder = bedrock_stream::BedrockStream::default();
        let mut acc = if self.skip_stream_damage_check {
            Accumulator::without_damage_check()
        } else {
            Accumulator::default()
        };
        let redact = |error: ModelError| headers.redact(error, &self.api_key);
        loop {
            let next = match clock.next_deadline() {
                Some((deadline, stall)) => tokio::time::timeout_at(deadline, bytes.next())
                    .await
                    .map_err(|_| self.stalled(stall))?,
                None => bytes.next().await,
            };
            let Some(chunk) = next else {
                break;
            };
            clock.saw_bytes();
            let chunk = chunk.map_err(|e| {
                let e = if self.cloud_gateway.is_some() {
                    e.without_url()
                } else {
                    e
                };
                redact(ModelError::Transport(e.to_string()))
            })?;
            let events = if bedrock {
                bedrock_decoder.push(chunk.as_ref())
            } else {
                decoder.push(chunk.as_ref())
            };
            for event in events {
                let event = event.map_err(redact)?;
                if !is_ping(&event) {
                    clock.saw_event();
                }
                acc.apply(&event, advisor_model, on_update)
                    .map_err(redact)?;
                if acc.finished() {
                    return acc.finish_with_metadata().map_err(redact);
                }
            }
        }
        acc.finish_with_metadata().map_err(redact)
    }

    pub(crate) fn stalled(&self, stall: timeouts::Stall) -> ModelError {
        ModelError::Transport(stall.message())
    }

    pub(crate) fn non_streaming_limit(&self) -> Duration {
        self.timeouts.resolve(self.connection(), 0).non_streaming
    }

    pub(crate) fn non_streaming_stalled(&self, limit: Duration) -> ModelError {
        ModelError::Transport(format!(
            "no complete response from the API within {}s",
            limit.as_secs_f64()
        ))
    }
}

fn is_ping(event: &noa_code_core::sse::SseEvent) -> bool {
    event.event == "ping"
        || serde_json::from_str::<Value>(&event.data).is_ok_and(|data| data["type"] == "ping")
}
