use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::inventory::DiscoveredTool;
use super::notifications::ListKind;
use super::prompts::PromptDefinition;
use super::server::HookRequest;
use super::{
    AuthenticationAction, AuthenticationError, Connection, ElicitationNotifications,
    ExpiredHttpSession, HttpStatusError, IoFuture, ReconnectMode, RpcError, RunningTool, Server,
    UnansweredToolCall, WireRequest, aborted_tool_call, env_millis, hook_request_active,
    round_trip, stopped_tool_call, timeout, tool_idle_timeout, wait_for_deadline,
};

type RpcReply = io::Result<Result<Value, RpcError>>;
type ExclusiveConnection<'a> = (
    tokio::sync::RwLockWriteGuard<'a, ()>,
    tokio::sync::MutexGuard<'a, Option<Connection>>,
);

enum ParallelAttempt {
    Finished(RpcReply),
    Failed(Arc<AtomicBool>, RpcReply),
    Skipped,
}

impl Server {
    pub(super) async fn request(
        &self,
        method: &str,
        params: Value,
        limit: Duration,
    ) -> io::Result<Result<Value, RpcError>> {
        self.request_on(WireRequest::new(method, params, None), limit, None, None)
            .await
    }

    pub(super) async fn read_resource(
        &self,
        uri: &str,
        response_limit: Option<usize>,
    ) -> io::Result<Result<Value, RpcError>> {
        let mut request = WireRequest::new("resources/read", json!({"uri":uri}), None);
        request.response_limit = response_limit;
        self.request_on(request, timeout("MCP_TIMEOUT", 30_000), None, None)
            .await
    }

    pub(super) fn request_on<'a>(
        &'a self,
        mut request: WireRequest<'a>,
        limit: Duration,
        session: Option<&'a ElicitationNotifications>,
        advertised: Option<AdvertisedItem<'a>>,
    ) -> IoFuture<'a, Result<Value, RpcError>> {
        Box::pin(self.until_connected(async move {
            let idle = (request.method == "tools/call")
                .then(|| {
                    tool_idle_timeout(
                        self.connector.reconnect_mode(),
                        self.tool_timeout,
                        env_millis("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT"),
                    )
                })
                .flatten();
            tokio::time::timeout(limit, async {
                let mut round_origin = None;
                let mut continued = 0;
                loop {
                    let origin = round_origin
                        .as_ref()
                        .map(RequestOrigin::Input)
                        .or_else(|| session.map(RequestOrigin::Url));
                    let result = self
                        .request_once(&request, idle, advertised, origin)
                        .await?;
                    let Err(RpcError::InputRequired(round)) = result else {
                        return Ok(result);
                    };
                    if continued == round_trip::MAX_ROUNDS {
                        return Ok(Err(RpcError::InvalidInputRound(
                            "MCP input round limit reached",
                        )));
                    }
                    continued += 1;
                    round_origin = Some(round.origin.clone());
                    if let Some(call) = RunningTool::current() {
                        let _waiting = call.waiting_for_input();
                        tokio::select! {
                            biased;
                            _ = call.until_stopped() => return Err(stopped_tool_call()),
                            _ = round.respond(&mut request.params) => {}
                        }
                    } else {
                        round.respond(&mut request.params).await;
                    }
                }
            })
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "MCP request timed out"))?
        }))
    }

    pub(super) async fn request_once(
        &self,
        request: &WireRequest<'_>,
        idle: Option<Duration>,
        advertised: Option<AdvertisedItem<'_>>,
        origin: Option<RequestOrigin<'_>>,
    ) -> io::Result<Result<Value, RpcError>> {
        let tool = match advertised {
            Some(AdvertisedItem::Tool(tool)) => Some(tool),
            _ => None,
        };
        let parallel = if request.parallel && origin.is_none() && !hook_request_active() {
            match self.request_in_parallel(request, idle, advertised).await {
                ParallelAttempt::Finished(result) => return result,
                ParallelAttempt::Failed(failed, result) => Some((failed, result)),
                ParallelAttempt::Skipped => None,
            }
        } else {
            None
        };
        let (_exclusive, mut current) = if hook_request_active() && origin.is_none() {
            match self
                .request_through_hook_window(request, idle, tool, advertised)
                .await
            {
                Ok(acquired) => acquired,
                Err(reply) => return reply,
            }
        } else if let Some(call) = RunningTool::current()
            && request.method != "tasks/cancel"
        {
            tokio::select! {
                biased;
                _ = call.until_stopped() => return Err(stopped_tool_call()),
                _ = wait_for_deadline(request.task_deadline) => {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "MCP task request timed out"));
                }
                current = self.acquire_exclusive() => current,
            }
        } else {
            self.acquire_exclusive().await
        };
        let prior_result = match parallel {
            Some((failed, result)) => match self.resume_after_parallel(&current, &failed, result) {
                Ok(result) => Some(result),
                Err(reply) => return reply,
            },
            None => None,
        };
        if prior_result.is_none() && self.connector.reconnect_mode() != ReconnectMode::Manual {
            self.discard_disconnected(&mut current);
        }
        if !self.online() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "MCP server is unavailable",
            ));
        }
        self.check_advertised(advertised)?;
        if let Some(origin) = origin {
            origin.check(current.as_ref())?;
        }
        if self.connector.cancelable_requests() {
            if current.is_none() {
                let connection = self.initialize().await?;
                self.remember_connection(&connection);
                *current = Some(connection);
            }
            return current
                .as_mut()
                .expect("initialized MCP connection")
                .request_with_idle(request.clone(), None)
                .await;
        }
        let mut connection = match current.take() {
            Some(connection) => connection,
            None => self
                .initialize()
                .await
                .inspect_err(|error| self.connection_error(error))?,
        };
        let mut in_flight = InFlightRequest(Some(self));
        let result = match prior_result {
            Some(result) => result,
            None => connection.request_with_idle(request.clone(), idle).await,
        };
        let mut result = match result {
            Err(error)
                if origin.is_none()
                    && !matches!(request.method, "tasks/update" | "tasks/cancel")
                    && can_repeat_request(&error, self.connector.reconnect_mode()) =>
            {
                self.repeat_on_new_connection(&mut connection, request, idle, &error)
                    .await
            }
            result => result,
        };
        if let (Ok(Err(RpcError::HeaderMismatch)), Some(tool)) = (&result, tool) {
            result = self
                .retry_tool_headers(&mut connection, tool, request.clone(), idle)
                .await;
        }
        if self.connector.retries_unanswered_tool_calls()
            && let Some(tool) = tool
            && result.as_ref().is_err_and(lost_tool_reply)
        {
            if origin.is_none() && tool.safe_to_repeat() {
                result = self
                    .repeat_unanswered_call(
                        &mut connection,
                        &mut current,
                        tool,
                        request,
                        idle,
                        result,
                    )
                    .await;
            }
            if let Err(error) = &result
                && aborted_tool_call(error).is_none()
            {
                in_flight.0 = None;
                if current.is_none() {
                    self.connection_error(error);
                }
                return Err(io::Error::other(UnansweredToolCall(self.name.clone())));
            }
        }
        in_flight.0 = None;
        if result
            .as_ref()
            .is_err_and(|error| aborted_tool_call(error).is_some_and(|abort| abort.cancelled))
        {
            self.remember_connection(&connection);
            *current = Some(connection);
            return result;
        }
        let result = result.inspect_err(|error| self.connection_error(error))?;
        self.needs_authentication
            .store(false, AtomicOrdering::Relaxed);
        self.remember_connection(&connection);
        *current = Some(connection);
        Ok(result)
    }

    async fn request_in_parallel(
        &self,
        request: &WireRequest<'_>,
        idle: Option<Duration>,
        advertised: Option<AdvertisedItem<'_>>,
    ) -> ParallelAttempt {
        let shared = self.request_gate.read().await;
        let mut fork = {
            let current = self.connection.lock().await;
            if let Err(error) = self.check_advertised(advertised) {
                return ParallelAttempt::Finished(Err(error));
            }
            current
                .as_ref()
                .filter(|connection| {
                    self.online()
                        && !connection
                            .notifications
                            .disconnected
                            .load(AtomicOrdering::Relaxed)
                })
                .and_then(Connection::fork)
        };
        let Some(connection) = fork.as_mut() else {
            return ParallelAttempt::Skipped;
        };
        let result = connection.request_with_idle(request.clone(), idle).await;
        if self.connector.cancelable_requests() {
            return ParallelAttempt::Finished(result);
        }
        match &result {
            Ok(Err(RpcError::HeaderMismatch)) => (),
            Ok(_) => return ParallelAttempt::Finished(result),
            Err(error) if aborted_tool_call(error).is_some_and(|abort| abort.cancelled) => {
                return ParallelAttempt::Finished(result);
            }
            Err(_) => (),
        }
        let id = connection.notifications.disconnected.clone();
        drop(fork);
        drop(shared);
        ParallelAttempt::Failed(id, result)
    }

    async fn acquire_exclusive(&self) -> ExclusiveConnection<'_> {
        let exclusive = self.request_gate.write().await;
        (exclusive, self.connection.lock().await)
    }

    async fn request_through_hook_window(
        &self,
        request: &WireRequest<'_>,
        idle: Option<Duration>,
        tool: Option<&Arc<DiscoveredTool>>,
        advertised: Option<AdvertisedItem<'_>>,
    ) -> Result<ExclusiveConnection<'_>, RpcReply> {
        let mut window = self.hook_window.subscribe();
        loop {
            let hook_calls = tokio::select! {
                biased;
                open = window.wait_for(Option::is_some) => {
                    open.expect("hook window publisher").clone().expect("open hook window")
                }
                connection = self.acquire_exclusive() => return Ok(connection),
            };
            if let Ok(slot) = hook_calls.reserve().await {
                if let Err(error) = self.check_advertised(advertised) {
                    return Err(Err(error));
                }
                let (reply, response) = oneshot::channel();
                slot.send(HookRequest {
                    method: request.method.to_owned(),
                    params: request.params.clone(),
                    tool: tool.cloned(),
                    idle,
                    response_limit: request.response_limit,
                    reply,
                });
                return Err(response
                    .await
                    .map_err(|_| {
                        io::Error::new(
                            io::ErrorKind::NotConnected,
                            "MCP connection stopped handling hook requests",
                        )
                    })
                    .and_then(|reply| reply));
            }
        }
    }

    fn resume_after_parallel(
        &self,
        current: &Option<Connection>,
        failed: &Arc<AtomicBool>,
        result: RpcReply,
    ) -> Result<RpcReply, RpcReply> {
        let same = current
            .as_ref()
            .is_some_and(|connection| Arc::ptr_eq(&connection.notifications.disconnected, failed));
        let recoverable = result.as_ref().is_err_and(|error| {
            can_repeat_request(error, self.connector.reconnect_mode())
                || self.connector.retries_unanswered_tool_calls() && lost_tool_reply(error)
        });
        if !self.online() || !(same || current.is_some() && recoverable) {
            if result.as_ref().is_err_and(lost_tool_reply)
                && self.connector.retries_unanswered_tool_calls()
            {
                return Err(Err(io::Error::other(UnansweredToolCall(self.name.clone()))));
            }
            return Err(result);
        }
        Ok(result)
    }

    async fn repeat_on_new_connection(
        &self,
        connection: &mut Connection,
        request: &WireRequest<'_>,
        idle: Option<Duration>,
        error: &io::Error,
    ) -> RpcReply {
        let refreshed = async {
            *connection = self.initialize().await?;
            connection.request_with_idle(request.clone(), idle).await
        }
        .await;
        if AuthenticationError::from_io(error).is_some()
            && let Err(error) = &refreshed
            && AuthenticationError::from_io(error).is_some()
        {
            self.needs_authentication
                .store(true, AtomicOrdering::Relaxed);
        }
        refreshed
    }

    async fn repeat_unanswered_call(
        &self,
        connection: &mut Connection,
        current: &mut Option<Connection>,
        tool: &Arc<DiscoveredTool>,
        request: &WireRequest<'_>,
        idle: Option<Duration>,
        result: RpcReply,
    ) -> RpcReply {
        match self.reconnect_unanswered_call().await {
            Ok(next) if self.has_tool(tool) => {
                *connection = next;
                connection.request_with_idle(request.clone(), idle).await
            }
            Ok(next) => {
                self.remember_connection(&next);
                *current = Some(next);
                result
            }
            Err(error) => Err(error),
        }
    }

    async fn reconnect_unanswered_call(&self) -> io::Result<Connection> {
        let mut connection = self.initialize().await?;
        if self.replace_tools(
            connection
                .tools(&self.name, self.connector.omit_tool_prefix())
                .await?,
        ) {
            self.inventory_updates
                .send_modify(|versions| versions.advance(ListKind::Tools));
        }
        Ok(connection)
    }

    async fn retry_tool_headers(
        &self,
        connection: &mut Connection,
        previous: &DiscoveredTool,
        request: WireRequest<'_>,
        idle: Option<Duration>,
    ) -> io::Result<Result<Value, RpcError>> {
        let tools = connection
            .tools(&self.name, self.connector.omit_tool_prefix())
            .await?;
        let schema = tools
            .entries
            .iter()
            .find(|tool| tool.remote == previous.remote)
            .filter(|tool| previous.headers_changed(tool, &request.params["arguments"]))
            .map(|tool| tool.wire_schema.clone());
        if self.replace_tools(tools) {
            self.inventory_updates
                .send_modify(|versions| versions.advance(ListKind::Tools));
        }
        let Some(schema) = schema else {
            return Ok(Err(RpcError::HeaderMismatch));
        };
        connection
            .request_with_idle(
                WireRequest {
                    schema: Some(&schema),
                    ..request
                },
                idle,
            )
            .await
    }

    fn check_advertised(&self, item: Option<AdvertisedItem<'_>>) -> io::Result<()> {
        match item {
            Some(AdvertisedItem::Tool(tool)) if !self.has_tool(tool) => Err(io::Error::other(
                "MCP tool definition changed before the call",
            )),
            Some(AdvertisedItem::Prompt(prompt))
                if !self
                    .prompts
                    .read()
                    .expect("MCP prompt inventory")
                    .as_ref()
                    .is_ok_and(|prompts| {
                        prompts.iter().any(|current| current.as_ref() == prompt)
                    }) =>
            {
                Err(io::Error::other(
                    "MCP prompt definition changed before the call",
                ))
            }
            _ => Ok(()),
        }
    }
}

struct InFlightRequest<'a>(Option<&'a Server>);

pub(super) fn lost_tool_reply(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::NotConnected
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
    ) && !can_repeat_request(error, ReconnectMode::Http)
        && error
            .get_ref()
            .is_none_or(|cause| !cause.is::<HttpStatusError>())
}

pub(super) fn can_repeat_request(error: &io::Error, mode: ReconnectMode) -> bool {
    (error.kind() == io::ErrorKind::NotConnected
        && (mode == ReconnectMode::Manual
            || error
                .get_ref()
                .is_some_and(|error| error.is::<ExpiredHttpSession>())))
        || AuthenticationError::from_io(error).is_some_and(|auth| {
            matches!(
                auth.action,
                AuthenticationAction::RefreshHelper | AuthenticationAction::RefreshOAuth
            )
        })
}

impl Drop for InFlightRequest<'_> {
    fn drop(&mut self) {
        if let Some(server) = self.0 {
            server.connection_error(&io::Error::new(
                io::ErrorKind::TimedOut,
                "MCP request stopped before a response",
            ));
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum AdvertisedItem<'a> {
    Tool(&'a Arc<DiscoveredTool>),
    Prompt(&'a PromptDefinition),
}

#[derive(Clone, Copy)]
pub(super) enum RequestOrigin<'a> {
    Url(&'a ElicitationNotifications),
    Input(&'a Arc<AtomicBool>),
    Connected,
}

impl RequestOrigin<'_> {
    fn check(self, current: Option<&Connection>) -> io::Result<()> {
        let changed = match self {
            Self::Url(session) => !current
                .and_then(|connection| connection.elicitation.as_ref())
                .is_some_and(|current| current.same_session(session)),
            Self::Input(origin) => !current.is_some_and(|connection| {
                Arc::ptr_eq(&connection.notifications.disconnected, origin)
            }),
            Self::Connected => current.is_none(),
        };
        if changed {
            let detail = match self {
                Self::Url(_) => "MCP session changed during URL authorization",
                Self::Input(_) => "MCP connection changed while waiting for input",
                Self::Connected => "MCP server disconnected",
            };
            return Err(io::Error::new(io::ErrorKind::NotConnected, detail));
        }
        Ok(())
    }
}
