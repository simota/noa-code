use std::future::{Future, poll_fn};
use std::io;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::progress::ToolProgress;
use super::server::{HookRequest, OpenHookWindow};
use super::{
    AbortedToolCall, Connection, HeaderMismatch, InputRound, IoFuture, MCP_HOOK_REQUEST,
    PENDING_SERVER_REQUEST_LIMIT, RpcError, RunningTool, ServerReply, ToolHeaders, WireRequest,
    aborted_tool_call, elicitation, hook_request_active, invalid, modern_request,
    respond_to_server, stopped_tool_call, tasks,
};

impl Connection {
    pub(super) fn exchange<'a>(
        &'a mut self,
        id: u64,
        mut request: WireRequest<'a>,
        outer: Option<u64>,
        idle: Option<Duration>,
    ) -> IoFuture<'a, Result<Value, RpcError>> {
        Box::pin(async move {
            if let Some(deadline) = request.task_deadline {
                return self.exchange_task(id, request, deadline).await;
            }
            let call = (request.method == "tools/call" && outer.is_none())
                .then(RunningTool::current)
                .flatten();
            if idle.is_none() && call.is_none() {
                return self.exchange_inner(id, request, outer).await;
            }
            request.params["_meta"]["progressToken"] = json!(id);
            let mut progress = ToolProgress::start(&self.notifications.progress, id, call.clone());
            let request = progress.wait(idle, self.exchange_inner(id, request, outer));
            let result = if let Some(call) = call {
                call.start();
                tokio::select! {
                    biased;
                    _ = call.until_stopped() => Err(stopped_tool_call()),
                    result = request => result,
                }
            } else {
                request.await
            };
            if let Err(error) = &result
                && let Some(abort) = aborted_tool_call(error)
            {
                let cancelled = self.cancel_tool_request(id, outer, abort.stopped).await;
                return Err(io::Error::new(
                    error.kind(),
                    AbortedToolCall {
                        stopped: abort.stopped,
                        cancelled,
                    },
                ));
            }
            result
        })
    }

    async fn exchange_task(
        &mut self,
        id: u64,
        request: WireRequest<'_>,
        deadline: tokio::time::Instant,
    ) -> io::Result<Result<Value, RpcError>> {
        if !self.modern {
            return Err(invalid("MCP tasks require protocol revision 2026-07-28"));
        }
        let call = (request.method != "tasks/cancel")
            .then(RunningTool::current)
            .flatten();
        let stopped = async {
            if let Some(call) = call {
                call.until_stopped().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        let reason = tokio::select! {
            biased;
            _ = stopped => true,
            _ = tokio::time::sleep_until(deadline) => false,
            result = self.exchange_inner(id, request, None) => return result,
        };
        let cancelled = self.cancel_tool_request(id, None, reason).await;
        let kind = if reason {
            io::ErrorKind::Interrupted
        } else {
            io::ErrorKind::TimedOut
        };
        Err(io::Error::new(
            kind,
            AbortedToolCall {
                stopped: reason,
                cancelled,
            },
        ))
    }

    async fn cancel_tool_request(&mut self, id: u64, outer: Option<u64>, stopped: bool) -> bool {
        let closed_response = self.transport.close_response_stream();
        if self.modern && closed_response {
            return true;
        }
        if !closed_response && !self.forked {
            let end = if outer.is_none() {
                self.next_id
            } else {
                id + 1
            };
            self.abandoned_ids.extend(id..end);
        }
        let cancel = self.transport.send(json!({
            "jsonrpc":"2.0",
            "method":"notifications/cancelled",
            "params":{"requestId":id,"reason":if stopped { "MCP background task stopped" } else { "MCP tool call idle timeout" }}
        }));
        tokio::time::timeout(Duration::from_millis(100), cancel)
            .await
            .is_ok_and(|result| result.is_ok())
    }

    async fn exchange_inner(
        &mut self,
        id: u64,
        request: WireRequest<'_>,
        outer: Option<u64>,
    ) -> io::Result<Result<Value, RpcError>> {
        let WireRequest {
            method,
            params,
            schema,
            tasks,
            response_limit,
            ..
        } = request;
        let _response_limit =
            response_limit.and_then(|bytes| self.transport.raise_response_limit(bytes));
        if let Err(error) = self.send_request(id, method, params, schema, tasks).await? {
            return Ok(Err(error));
        }
        loop {
            let value = if outer.is_none() {
                match self.buffered_reply.take() {
                    Some(reply) => reply,
                    None => self.transport.receive().await?,
                }
            } else {
                self.transport.receive().await?
            };
            if value["jsonrpc"] != "2.0" {
                return Err(invalid("MCP message is not JSON-RPC 2.0"));
            }
            if value["method"].is_string() {
                if self.modern && value.get("id").is_some() {
                    return Err(invalid(
                        "MCP server sent a request on a stateless connection",
                    ));
                }
                self.answer_server(id, value).await?;
                continue;
            }
            match value["id"].as_u64() {
                Some(reply) if reply == id => {}
                Some(reply) if self.abandoned_ids.remove(&reply) => continue,
                Some(reply) if outer == Some(reply) && self.buffered_reply.is_none() => {
                    self.buffered_reply = Some(value);
                    continue;
                }
                _ => return Err(invalid("unexpected MCP response ID")),
            }
            return self.read_reply(method, tasks, &value);
        }
    }

    async fn send_request(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        schema: Option<&Value>,
        tasks: bool,
    ) -> io::Result<Result<(), RpcError>> {
        let headers = if self.transport.supports_tool_headers()
            && let Some(schema) = schema
        {
            match ToolHeaders::parse(schema)
                .and_then(|headers| headers.values(&params["arguments"]))
            {
                Ok(headers) => headers,
                Err(reason) => return Ok(Err(RpcError::InvalidToolHeaders(reason))),
            }
        } else {
            Vec::new()
        };
        let actions: Vec<_> = if self.modern && self.elicitation.is_some() {
            params["inputResponses"]
                .as_object()
                .into_iter()
                .flat_map(|responses| responses.values())
                .filter_map(|response| response["action"].as_str().map(str::to_owned))
                .collect()
        } else {
            Vec::new()
        };
        let message = if self.modern {
            let mut capabilities = self.client_capabilities();
            if tasks {
                capabilities["extensions"][tasks::CAPABILITY] = json!({});
            }
            modern_request(id, method, params, capabilities)
        } else {
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        };
        if let Err(error) = self
            .transport
            .send_with_tool_headers(message, headers)
            .await
        {
            if error
                .get_ref()
                .is_some_and(|cause| cause.is::<HeaderMismatch>())
            {
                return Ok(Err(RpcError::HeaderMismatch));
            }
            return Err(error);
        }
        if let Some(session) = &self.elicitation {
            for action in actions {
                session.response_sent(&action);
            }
        }
        Ok(Ok(()))
    }

    fn read_reply(
        &self,
        method: &str,
        tasks: bool,
        value: &Value,
    ) -> io::Result<Result<Value, RpcError>> {
        match (value.get("result"), value.get("error")) {
            (Some(result), None) => {
                if result["resultType"] == "task" {
                    return if self.modern && method == "tools/call" && tasks {
                        Ok(Ok(result.clone()))
                    } else {
                        Ok(Err(RpcError::UnsupportedTask))
                    };
                }
                if self.modern {
                    match result.get("resultType") {
                        None => {}
                        Some(kind) if kind == "complete" => {}
                        Some(kind) if kind == "input_required" => {
                            if !matches!(method, "tools/call" | "prompts/get" | "resources/read") {
                                return Err(invalid(
                                    "unexpected MCP input_required result for this method",
                                ));
                            }
                            return Ok(Err(
                                match InputRound::parse(
                                    result,
                                    self.notifications.disconnected.clone(),
                                    self.elicitation.clone(),
                                    self.roots.clone(),
                                ) {
                                    Ok(round) => RpcError::InputRequired(round),
                                    Err(reason) => RpcError::InvalidInputRound(reason),
                                },
                            ));
                        }
                        Some(_) => return Err(invalid("unsupported MCP result type")),
                    }
                }
                Ok(Ok(result.clone()))
            }
            (None, Some(error)) => {
                let code = error["code"]
                    .as_i64()
                    .ok_or_else(|| invalid("invalid MCP JSON-RPC error"))?;
                Ok(Err(if code == -32042 && !self.modern {
                    RpcError::UrlRequired {
                        urls: elicitation::RequiredUrl::list(&error["data"]),
                        session: self.elicitation.clone(),
                    }
                } else {
                    RpcError::Other(code)
                }))
            }
            _ => Err(invalid("invalid MCP JSON-RPC response")),
        }
    }

    async fn answer_server(&mut self, id: u64, message: Value) -> io::Result<()> {
        let notifications = self.notifications.clone();
        let eliciting = message["method"] == "elicitation/create"
            && message.get("id").is_some()
            && self.elicitation.is_some();
        let _pause = eliciting
            .then(|| notifications.pause_progress(id))
            .flatten();
        let respond = |message: Value| {
            let notifications = notifications.clone();
            Box::pin(async move { respond_to_server(&message, Some(&notifications)).await })
        };
        let Some(window) = self
            .hook_window
            .clone()
            .filter(|_| eliciting && !hook_request_active())
        else {
            return self.send_server_reply(respond(message).await).await;
        };
        let hook_turn = self.hook_turn.clone();
        let _turn = hook_turn.lock().await;
        let mut replies = vec![respond(message)];
        let (send, mut requests) = mpsc::channel(1);
        window.send_replace(Some(send));
        let window = OpenHookWindow(window);
        loop {
            if replies.is_empty() {
                window.close(&mut requests);
            }
            let receive = !replies.is_empty()
                && replies.len() < PENDING_SERVER_REQUEST_LIMIT
                && self.buffered_reply.is_none()
                && self.transport.can_receive_while_responding();
            let Some(HookRequest {
                method,
                params,
                tool,
                idle,
                response_limit,
                mut reply,
            }) = (tokio::select! {
                biased;
                answer = next_ready(&mut replies), if !replies.is_empty() => {
                    self.send_server_reply(answer).await?;
                    continue;
                }
                request = requests.recv() => request,
                incoming = self.transport.receive(), if receive => {
                    let value = incoming?;
                    if value["jsonrpc"] != "2.0" {
                        return Err(invalid("MCP message is not JSON-RPC 2.0"));
                    }
                    if value["method"].is_string() {
                        replies.push(respond(value));
                    } else {
                        match value["id"].as_u64() {
                            Some(reply) if reply == id => self.buffered_reply = Some(value),
                            Some(reply) if self.abandoned_ids.remove(&reply) => (),
                            _ => return Err(invalid("unexpected MCP response ID")),
                        }
                    }
                    continue;
                }
            })
            else {
                return Ok(());
            };
            if reply.is_closed() {
                continue;
            }
            let nested = self.next_request_id();
            let separate_response = self.transport.begin_nested_request();
            let mut ready = Vec::new();
            let outcome = {
                let mut request = WireRequest::new(&method, params, tool.as_deref());
                request.response_limit = response_limit;
                let work =
                    MCP_HOOK_REQUEST.scope((), self.exchange(nested, request, Some(id), idle));
                tokio::pin!(work);
                loop {
                    tokio::select! {
                        biased;
                        result = &mut work => break Some(result),
                        _ = reply.closed() => break None,
                        answer = next_ready(&mut replies), if !replies.is_empty() => {
                            ready.extend(answer);
                            if replies.is_empty() {
                                window.close(&mut requests);
                            }
                        }
                    }
                }
            };
            self.transport.end_nested_request();
            match outcome {
                Some(result) => {
                    let _ = reply.send(result);
                }
                None if !separate_response => {
                    self.abandoned_ids.insert(nested);
                }
                None => {}
            }
            for reply in ready {
                self.send_server_reply(Some(reply)).await?;
            }
        }
    }

    async fn send_server_reply(&mut self, response: Option<ServerReply>) -> io::Result<()> {
        if let Some(response) = response {
            let transport = &mut self.transport;
            response
                .send_with(|message| transport.send(message))
                .await?;
        }
        Ok(())
    }
}

pub(super) async fn next_ready<F: Future>(replies: &mut Vec<Pin<Box<F>>>) -> F::Output {
    poll_fn(|cx| {
        for (index, reply) in replies.iter_mut().enumerate() {
            if let Poll::Ready(value) = reply.as_mut().poll(cx) {
                drop(replies.remove(index));
                return Poll::Ready(value);
            }
        }
        Poll::Pending
    })
    .await
}
