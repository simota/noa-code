use std::collections::{BTreeSet, HashSet};
use std::time::Duration;

use noa_code_core::{
    Block, Message, ModelClient, ModelError, ModelUpdate, Request, Response, Role, StopReason,
    TokenUsage, Tool, ToolResultPart, ToolSearchCatalog, mcp_tool_server, valid_mcp_name,
};
use serde_json::Value;

use crate::{
    Failure, Observer, PromptCacheInputs, RecordedUsage, RequestActivity, RequestExtensions, Retry,
    model_fallback, retry::Capacity,
};

pub async fn send_with_retry(
    client: &dyn ModelClient,
    request: &Request<'_>,
    retry: Retry,
    observer: &mut dyn Observer,
) -> Result<Response, Failure> {
    observer.on_model_request();
    send_attempts(
        client,
        (request, None, &[]),
        retry,
        observer,
        false,
        &mut RequestMetrics::default(),
    )
    .await
}

#[derive(Default)]
pub(crate) struct RequestMetrics {
    api_duration: Duration,
    tokens: Option<TokenUsage>,
    effort: Option<String>,
    mcp_servers: BTreeSet<String>,
    cache_inputs: Option<PromptCacheInputs>,
    extensions: Option<Box<RequestExtensions>>,
}

impl RequestMetrics {
    pub(crate) fn recorded(self, model: Option<&str>) -> Option<RecordedUsage> {
        let tokens = self.tokens?;
        Some(RecordedUsage {
            model: model.map(str::to_owned),
            tokens,
            api_duration_ms: Some(self.api_duration.as_millis().try_into().unwrap_or(u64::MAX)),
            activity: Some(RequestActivity::now(
                self.mcp_servers,
                self.cache_inputs,
                self.extensions,
            )),
            effort: self.effort,
        })
    }
}

pub(crate) async fn send_attempts(
    client: &dyn ModelClient,
    (request, catalog, tools): (&Request<'_>, Option<ToolSearchCatalog<'_>>, &[&dyn Tool]),
    retry: Retry,
    observer: &mut dyn Observer,
    can_switch: bool,
    metrics: &mut RequestMetrics,
) -> Result<Response, Failure> {
    let mut attempt = 1;
    let mut capacity_wait = Duration::ZERO;
    loop {
        if observer.budget_exhausted() {
            return Err(Failure {
                error: ModelError::BudgetExceeded,
                attempts: attempt - 1,
            });
        }
        let started = std::time::Instant::now();
        let effort = client.request_effort();
        let (result, elapsed) = if observer.streams_display_batches() {
            send_with_display_batches(client, (request, catalog, tools), observer).await
        } else {
            let mut show = |update: ModelUpdate<'_>| match update {
                ModelUpdate::Text(text) => observer.on_text(text),
                ModelUpdate::ToolCall { name } => start_streaming_call(tools, name),
                ModelUpdate::ServerTool { model, block } => observer.on_server_tool(model, block),
            };
            (
                client
                    .stream_with_updates(request, catalog, &mut show)
                    .await,
                started.elapsed(),
            )
        };
        metrics.api_duration = metrics.api_duration.saturating_add(elapsed);
        observer.on_model_attempt(elapsed);
        match result {
            Ok((response, usage)) => {
                metrics.effort = effort;
                metrics.mcp_servers = mcp_servers_for_request(request.messages);
                metrics.extensions = observer
                    .request_extensions(request, &metrics.mcp_servers)
                    .map(Box::new);
                metrics.cache_inputs = (usage.cache_read_input_tokens.unwrap_or_default() != 0
                    || usage.cache_write_input_tokens.unwrap_or_default() != 0)
                    .then(|| PromptCacheInputs::capture(request, catalog));
                observer.on_usage(&usage);
                metrics.tokens = Some(usage);
                return validate_tool_use(response).map_err(|error| Failure {
                    error,
                    attempts: attempt,
                });
            }
            Err(error)
                if error.is_transient()
                    && retry.may_retry(&error, attempt, capacity_wait)
                    && !(can_switch && model_fallback::switch_without_retry(&error)) =>
            {
                let delay = retry.delay(&error, attempt);
                if Capacity::of(&error).is_some() {
                    capacity_wait = capacity_wait.saturating_add(delay);
                }
                attempt += 1;
                observer.on_retry(&error, delay, attempt, retry.attempts.max(attempt));
                (retry.sleep)(delay).await;
            }
            Err(error) => {
                return Err(Failure {
                    error,
                    attempts: attempt,
                });
            }
        }
    }
}

fn mcp_servers_for_request(messages: &[Message]) -> BTreeSet<String> {
    let Some(last_reply) = messages
        .iter()
        .rposition(|message| message.role == Role::Assistant)
    else {
        return BTreeSet::new();
    };
    let result_ids: HashSet<_> = messages[last_reply + 1..]
        .iter()
        .flat_map(|message| &message.blocks)
        .filter_map(|block| match block {
            Block::ToolResult {
                call_id,
                parts,
                is_error,
                ..
            } if !is_error || parts.contains(&ToolResultPart::McpServerError) => Some(call_id),
            _ => None,
        })
        .collect();
    messages[last_reply]
        .blocks
        .iter()
        .filter_map(|block| match block {
            Block::ToolCall { id, name, .. } if result_ids.contains(id) => mcp_tool_server(name),
            _ => None,
        })
        .filter(|server| valid_mcp_name(server))
        .map(str::to_owned)
        .collect()
}

fn start_streaming_call(tools: &[&dyn Tool], name: &str) {
    if let Some(tool) = tools.iter().find(|tool| tool.spec().name == name) {
        tool.on_streaming_call();
    }
}

async fn send_with_display_batches(
    client: &dyn ModelClient,
    (request, catalog, tools): (&Request<'_>, Option<ToolSearchCatalog<'_>>, &[&dyn Tool]),
    observer: &mut dyn Observer,
) -> (Result<(Response, TokenUsage), ModelError>, Duration) {
    use std::task::Poll;

    enum Update {
        Text(String),
        ServerTool(Option<String>, Value),
    }

    #[derive(Default)]
    struct Pending {
        updates: std::collections::VecDeque<Update>,
        finished: bool,
    }

    let pending = std::sync::Mutex::new(Pending::default());
    let readiness = futures_util::task::AtomicWaker::new();
    let fetch = async {
        let mut show = |update: ModelUpdate<'_>| {
            let mut pending = pending.lock().expect("display updates");
            match update {
                ModelUpdate::Text("") => return,
                ModelUpdate::ToolCall { name } => return start_streaming_call(tools, name),
                ModelUpdate::Text(text) => match pending.updates.back_mut() {
                    Some(Update::Text(buffer)) => buffer.push_str(text),
                    _ => pending.updates.push_back(Update::Text(text.to_owned())),
                },
                ModelUpdate::ServerTool { model, block } => pending
                    .updates
                    .push_back(Update::ServerTool(model.map(str::to_owned), block.clone())),
            }
            drop(pending);
            readiness.wake();
        };
        let started = std::time::Instant::now();
        let result = client
            .stream_with_updates(request, catalog, &mut show)
            .await;
        let elapsed = started.elapsed();
        pending.lock().expect("display updates").finished = true;
        readiness.wake();
        (result, elapsed)
    };
    let render = async {
        let next = || {
            std::future::poll_fn(|cx| {
                readiness.register(cx.waker());
                let mut pending = pending.lock().expect("display updates");
                if let Some(update) = pending.updates.pop_front() {
                    Poll::Ready(Some(update))
                } else if pending.finished {
                    Poll::Ready(None)
                } else {
                    Poll::Pending
                }
            })
        };
        while let Some(update) = next().await {
            match update {
                Update::Text(text) => observer.on_stream_text(&text).await,
                Update::ServerTool(model, block) => {
                    observer.on_server_tool(model.as_deref(), &block)
                }
            }
        }
    };
    futures_util::future::join(fetch, render).await.0
}

fn validate_tool_use(response: Response) -> Result<Response, ModelError> {
    if response.stop == StopReason::ToolUse
        && !response
            .blocks
            .iter()
            .any(|block| matches!(block, Block::ToolCall { .. }))
    {
        return Err(ModelError::Protocol(
            "stop_reason tool_use without a tool_use block".into(),
        ));
    }
    Ok(response)
}
