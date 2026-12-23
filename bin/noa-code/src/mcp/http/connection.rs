use std::io::{self, ErrorKind};
use std::time::Duration;

use noa_code_core::encode_base64;
use noa_code_tools::mcp::{
    AuthenticationAction, AuthenticationError, ExpiredHttpSession, HeaderMismatch, HttpStatusError,
    IncomingMessages, IoFuture, ListSubscription, MODERN_PROTOCOL, ResponseLane,
    ServerNotifications, Transport,
};
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue};
use reqwest::{Method, RequestBuilder, Response, StatusCode, Url};
use serde_json::Value;
use tokio::task::JoinHandle;

use crate::mcp::oauth;

use super::listeners::{listen_for_list_changes, listen_for_server_messages};
use super::wire::{
    EventStream, content_type, invalid, legacy_endpoint, parse_message, read_json, send_reply,
    send_until_response, session_header,
};
use super::{JSON, LAST_EVENT_ID, MCP_METHOD, MCP_NAME, Remote, SESSION, SSE, VERSION};

pub(super) struct HttpConnection {
    pub(super) remote: Remote,
    pub(super) post_url: Url,
    pub(super) session: Option<HeaderValue>,
    pub(super) protocol: Option<&'static str>,
    pub(super) incoming: Option<Incoming>,
    pub(super) outer_response: Option<Incoming>,
    pub(super) legacy: bool,
    pub(super) notifications: Option<ServerNotifications>,
    pub(super) listener: Option<NotificationStream>,
    pub(super) used_helper_auth: bool,
    pub(super) used_oauth: bool,
}

pub(super) struct NotificationStream(JoinHandle<()>);

impl Drop for NotificationStream {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) enum Incoming {
    Json(Response),
    Message(Value),
    Events(Box<EventStream>),
    Background(IncomingMessages),
    Routed(ResponseLane),
}

impl Transport for HttpConnection {
    fn send(&mut self, message: Value) -> IoFuture<'_, ()> {
        self.send_with_tool_headers(message, Vec::new())
    }

    fn fork(&self) -> Option<Box<dyn Transport>> {
        let incoming = if self.legacy {
            let Some(Incoming::Background(messages)) = &self.incoming else {
                return None;
            };
            Some(Incoming::Routed(messages.responses().lane()))
        } else {
            None
        };
        Some(Box::new(Self {
            remote: self.remote.clone(),
            post_url: self.post_url.clone(),
            session: self.session.clone(),
            protocol: self.protocol,
            incoming,
            outer_response: None,
            legacy: self.legacy,
            notifications: self.notifications.clone(),
            listener: None,
            used_helper_auth: self.used_helper_auth,
            used_oauth: self.used_oauth,
        }))
    }

    fn supports_tool_headers(&self) -> bool {
        self.protocol == Some(MODERN_PROTOCOL)
    }

    fn send_with_tool_headers(
        &mut self,
        message: Value,
        headers: Vec<(String, String)>,
    ) -> IoFuture<'_, ()> {
        Box::pin(async move { self.post(message, &headers).await })
    }

    fn receive(&mut self) -> IoFuture<'_, Value> {
        Box::pin(self.read())
    }

    fn can_receive_while_responding(&self) -> bool {
        matches!(
            self.incoming,
            Some(Incoming::Events(_) | Incoming::Background(_) | Incoming::Routed(_))
        )
    }

    fn set_protocol(&mut self, protocol: &'static str) {
        self.protocol = Some(protocol);
    }

    fn retry_discovery_in_place(&self, error: &io::Error) -> bool {
        !self.legacy
            || error
                .get_ref()
                .is_some_and(|cause| cause.is::<HttpStatusError>())
    }

    fn close_response_stream(&mut self) -> bool {
        if self.legacy {
            return false;
        }
        self.incoming = None;
        true
    }

    fn set_notifications(&mut self, notifications: ServerNotifications) {
        self.notifications = Some(notifications);
        if self.legacy
            && let Some(Incoming::Events(stream)) = self.incoming.take()
        {
            self.receive_legacy_events(stream);
        }
    }

    fn subscribe_lists(&mut self, subscription: ListSubscription) -> IoFuture<'_, ()> {
        let request = self.post_request(subscription.request(), &[]);
        self.listener = Some(NotificationStream(tokio::spawn(listen_for_list_changes(
            request,
            subscription,
            self.remote.response_timeout,
        ))));
        Box::pin(async { Ok(()) })
    }

    fn begin_nested_request(&mut self) -> bool {
        if !self.legacy {
            self.outer_response = self.incoming.take();
        }
        !self.legacy
    }

    fn end_nested_request(&mut self) {
        if !self.legacy {
            self.incoming = self.outer_response.take();
        }
    }
}

impl HttpConnection {
    fn request(&self, method: Method, url: Url) -> RequestBuilder {
        let mut req = self
            .remote
            .http
            .request(method, url)
            .headers(self.remote.headers.clone());
        if let Some(session) = &self.session {
            req = req.header(SESSION, session.clone());
        }
        if let Some(protocol) = self.protocol {
            req = req.header(VERSION, protocol);
        }
        if let Some(trace) = noa_code_tools::hooks::active_trace_context() {
            req = req.header("traceparent", trace.traceparent);
            if let Some(state) = trace.tracestate {
                req = req.header("tracestate", state);
            }
        }
        req
    }

    pub(super) async fn open_legacy(&mut self) -> io::Result<()> {
        let mut events = self.events(None).await?;
        let endpoint = events
            .next()
            .await?
            .filter(|event| event.event == "endpoint")
            .ok_or_else(|| invalid("MCP SSE server did not provide a POST endpoint"))?;
        self.post_url = legacy_endpoint(&self.remote.url, &endpoint.data)?;
        self.legacy = true;
        self.receive_legacy_events(Box::new(events));
        Ok(())
    }

    fn receive_legacy_events(&mut self, stream: Box<EventStream>) {
        let incoming = match &self.notifications {
            Some(notifications) => {
                let post = self.rpc_post();
                let timeout = self.remote.response_timeout;
                Incoming::Background(IncomingMessages::spawn(
                    *stream,
                    |events| Box::pin(events.read_message()),
                    notifications.clone(),
                    move |reply| {
                        let request = post.try_clone().expect("bodyless MCP POST request");
                        Box::pin(send_reply(request.json(&reply), timeout))
                    },
                ))
            }
            None => Incoming::Events(stream),
        };
        self.incoming = Some(incoming);
    }

    async fn events(&self, cursor: Option<HeaderValue>) -> io::Result<EventStream> {
        let mut request = self.event_request();
        if let Some(cursor) = cursor {
            request = request.header(LAST_EVENT_ID, cursor);
        }
        let response = send_until_response(request, self.remote.response_timeout).await?;
        self.response_status(&response, false).await?;
        EventStream::new(response)
    }

    fn event_request(&self) -> RequestBuilder {
        self.request(Method::GET, self.remote.url.clone())
            .header(ACCEPT, SSE)
    }

    fn start_notification_listener(&mut self) {
        if self.legacy || self.listener.is_some() || self.protocol != Some("2025-11-25") {
            return;
        }
        if let Some(notifications) = &self.notifications {
            self.listener = Some(NotificationStream(tokio::spawn(
                listen_for_server_messages(
                    self.event_request(),
                    self.rpc_post(),
                    notifications.clone(),
                    self.session.is_some(),
                    self.remote.response_timeout,
                ),
            )));
        }
    }

    async fn post(&mut self, message: Value, headers: &[(String, String)]) -> io::Result<()> {
        let initialize = self.protocol.is_none() && message["method"] == "initialize";
        let expects_reply = message.get("id").is_some() && message.get("method").is_some();
        if let Some(Incoming::Routed(lane)) = &self.incoming {
            lane.register(&message);
        }
        if message["method"] == "notifications/roots/list_changed" {
            self.start_notification_listener();
        }
        let mut response = self.post_message(&message, headers).await?;
        if !self.legacy
            && initialize
            && matches!(
                response.status(),
                StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
            )
        {
            drop(response);
            self.open_legacy().await?;
            response = self.post_message(&message, headers).await?;
        }
        if self.protocol == Some(MODERN_PROTOCOL)
            && expects_reply
            && matches!(
                response.status(),
                StatusCode::BAD_REQUEST
                    | StatusCode::NOT_FOUND
                    | StatusCode::METHOD_NOT_ALLOWED
                    | StatusCode::UNSUPPORTED_MEDIA_TYPE
            )
        {
            let status = response.status();
            if let Some(reply) = modern_error_response(response, &message).await? {
                if status == StatusCode::BAD_REQUEST
                    && message["method"] == "tools/call"
                    && reply["error"]["code"] == HeaderMismatch::CODE
                    && reply["error"]["message"].is_string()
                {
                    return Err(io::Error::other(HeaderMismatch));
                }
                self.incoming = Some(Incoming::Message(reply));
                return Ok(());
            }
            return self.status(status, false);
        }
        self.response_status(&response, message["method"] == "tools/call")
            .await
            .map_err(|error| {
                if !expects_reply && error.kind() == ErrorKind::NotConnected {
                    io::Error::new(
                        ErrorKind::ConnectionAborted,
                        "MCP HTTP session expired after submitting a request",
                    )
                } else {
                    error
                }
            })?;
        if message["method"] == "notifications/initialized"
            && self
                .notifications
                .as_ref()
                .is_some_and(ServerNotifications::wants_stream)
        {
            self.start_notification_listener();
        }
        if self.legacy || !expects_reply {
            return Ok(());
        }
        if initialize && let Some(session) = response.headers().get(SESSION) {
            self.session = Some(session_header(session)?);
        }
        self.incoming = Some(if content_type(&response).eq_ignore_ascii_case(JSON) {
            Incoming::Json(response)
        } else {
            Incoming::Events(Box::new(EventStream::new(response)?))
        });
        Ok(())
    }

    async fn post_message(
        &self,
        message: &Value,
        headers: &[(String, String)],
    ) -> io::Result<Response> {
        send_until_response(
            self.post_request(message, headers),
            self.remote.response_timeout,
        )
        .await
    }

    pub(super) fn post_request(
        &self,
        message: &Value,
        headers: &[(String, String)],
    ) -> RequestBuilder {
        let mut request = self.rpc_post().json(message);
        if self.protocol == Some(MODERN_PROTOCOL)
            && let Some(method) = message["method"].as_str()
        {
            request = request.header(MCP_METHOD, method);
            let name = match method {
                "tools/call" | "prompts/get" => message["params"]["name"].as_str(),
                "resources/read" => message["params"]["uri"].as_str(),
                "tasks/get" | "tasks/update" | "tasks/cancel" => {
                    message["params"]["taskId"].as_str()
                }
                _ => None,
            };
            if let Some(name) = name {
                request = request.header(MCP_NAME, routing_header_value(name));
            }
            if method == "tools/call" {
                for (name, value) in headers {
                    let mut value = HeaderValue::from_str(&routing_header_value(value))
                        .expect("encoded MCP HTTP header value");
                    value.set_sensitive(true);
                    request = request.header(name.as_str(), value);
                }
            }
        }
        request
    }

    fn rpc_post(&self) -> RequestBuilder {
        self.request(Method::POST, self.post_url.clone())
            .header(ACCEPT, "application/json, text/event-stream")
    }

    async fn response_status(&self, response: &Response, tool_call: bool) -> io::Result<()> {
        let status = response.status();
        if status == StatusCode::FORBIDDEN
            && let Some(entry) = &self.remote.oauth
            && (self.used_oauth || !self.remote.headers.contains_key(AUTHORIZATION))
            && let Some(challenge) = oauth::insufficient_scope(response.headers())
        {
            if let Err(error) = entry
                .remember_scope(self.remote.headers.get(AUTHORIZATION), &challenge)
                .await
            {
                eprintln!("Cannot save the MCP OAuth scope request: {}", error.kind());
            }
            return Err(AuthenticationError::insufficient_scope(challenge.scope));
        }
        self.status(status, tool_call)
    }

    pub(super) fn status(&self, status: StatusCode, tool_call: bool) -> io::Result<()> {
        if status.is_success() {
            Ok(())
        } else if status == StatusCode::NOT_FOUND && self.session.is_some() {
            Err(io::Error::new(ErrorKind::NotConnected, ExpiredHttpSession))
        } else if status == StatusCode::UNAUTHORIZED
            || status == StatusCode::FORBIDDEN
                && (self.used_helper_auth || !tool_call && !self.used_oauth)
        {
            if !self.used_helper_auth
                && !self.used_oauth
                && self.remote.headers.contains_key(AUTHORIZATION)
            {
                return Err(io::Error::new(
                    ErrorKind::PermissionDenied,
                    format!(
                        "MCP server rejected the configured Authorization header (HTTP {})",
                        status.as_u16()
                    ),
                ));
            }
            let refresh = self.used_oauth
                && self
                    .remote
                    .oauth
                    .as_ref()
                    .zip(self.remote.headers.get(AUTHORIZATION))
                    .is_some_and(|(entry, header)| entry.reject(header));
            let action = match (self.used_helper_auth, tool_call) {
                _ if refresh => AuthenticationAction::RefreshOAuth,
                (true, true) => AuthenticationAction::RefreshHelper,
                (true, false) => AuthenticationAction::HelperRejected,
                (false, _) => AuthenticationAction::Authenticate,
            };
            Err(io::Error::new(
                ErrorKind::PermissionDenied,
                AuthenticationError {
                    http_status: status.as_u16(),
                    action,
                    scope: None,
                },
            ))
        } else {
            let kind = if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
                ErrorKind::ConnectionAborted
            } else {
                ErrorKind::Other
            };
            Err(io::Error::new(kind, HttpStatusError(status.as_u16())))
        }
    }

    async fn read(&mut self) -> io::Result<Value> {
        loop {
            let stream = match self.incoming.as_mut() {
                Some(Incoming::Background(messages)) => return messages.receive().await,
                Some(Incoming::Routed(lane)) => return lane.receive().await,
                Some(Incoming::Message(_)) => {
                    let Some(Incoming::Message(message)) = self.incoming.take() else {
                        unreachable!()
                    };
                    return Ok(message);
                }
                Some(Incoming::Json(response)) => {
                    let value = read_json(response).await;
                    self.incoming = None;
                    return value;
                }
                Some(Incoming::Events(stream)) => stream,
                None => return Err(invalid("MCP HTTP response is missing")),
            };
            match stream.next().await {
                Ok(Some(event)) if event.event == "message" && !event.data.trim().is_empty() => {
                    return parse_message(event.data.as_bytes());
                }
                Ok(Some(_)) => {}
                result => {
                    let error = result.err().unwrap_or_else(|| {
                        io::Error::new(
                            ErrorKind::UnexpectedEof,
                            "MCP SSE stream closed before a response",
                        )
                    });
                    if self.legacy
                        || error.kind() == ErrorKind::InvalidData
                        || self.protocol.is_none()
                        || self.protocol == Some(MODERN_PROTOCOL)
                    {
                        return Err(error);
                    }
                    let cursor = stream
                        .decoder
                        .last_event_id()
                        .or(stream.previous_event_id.as_deref())
                        .filter(|cursor| !cursor.is_empty())
                        .ok_or(error)?
                        .to_owned();
                    let retry = stream.decoder.retry_millis().or(stream.previous_retry);
                    let header = HeaderValue::from_str(&cursor)
                        .map_err(|_| invalid("Invalid MCP SSE event ID"))?;
                    tokio::time::sleep(Duration::from_millis(retry.unwrap_or(1000).max(100))).await;
                    let mut next = self.events(Some(header)).await.map_err(|error| {
                        if error.kind() == ErrorKind::NotConnected {
                            io::Error::new(ErrorKind::ConnectionAborted, ExpiredHttpSession)
                        } else {
                            error
                        }
                    })?;
                    next.previous_event_id = Some(cursor);
                    next.previous_retry = retry;
                    self.incoming = Some(Incoming::Events(Box::new(next)));
                }
            }
        }
    }
}

async fn modern_error_response(
    mut response: Response,
    request: &Value,
) -> io::Result<Option<Value>> {
    match read_json(&mut response).await {
        Ok(reply)
            if reply["jsonrpc"] == "2.0"
                && reply["id"] == request["id"]
                && reply.get("method").is_none()
                && reply.get("result").is_none() =>
        {
            Ok(reply["error"]["code"].is_i64().then_some(reply))
        }
        Ok(_) => Ok(None),
        Err(error) if error.kind() == ErrorKind::InvalidData => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn routing_header_value(value: &str) -> String {
    if value.starts_with([' ', '\t'])
        || value.ends_with([' ', '\t'])
        || value.starts_with("=?base64?") && value.ends_with("?=")
        || !value
            .bytes()
            .all(|byte| byte == b'\t' || (b' '..=b'~').contains(&byte))
    {
        format!("=?base64?{}?=", encode_base64(value.as_bytes()))
    } else {
        value.to_owned()
    }
}
