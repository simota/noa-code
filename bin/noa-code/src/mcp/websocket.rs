use std::io::{self, ErrorKind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::{SinkExt, StreamExt};
use noa_code_tools::mcp::{
    AuthenticationAction, AuthenticationError, Connector, IoFuture, MessageTooLarge, ReconnectMode,
    ResponseRouter, RoutedTransport, ServerNotifications, Transport, respond_to_server,
};
use reqwest::{Url, header::HeaderMap};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Error as WebSocketError;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{
    HeaderName, HeaderValue, Request, header::SEC_WEBSOCKET_PROTOCOL,
};
use tokio_tungstenite::tungstenite::protocol::{Message, WebSocketConfig};
use tokio_tungstenite::{WebSocketStream, client_async_tls_with_config};

use super::{REMOTE_MESSAGE_LIMIT, headers::Helper};

pub(super) fn endpoint(value: &str) -> Result<Url, &'static str> {
    let url = Url::parse(value).map_err(|_| "Invalid MCP WebSocket URL")?;
    if !matches!(url.scheme(), "ws" | "wss")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("MCP WebSocket URL must use ws or wss without userinfo or a fragment");
    }
    Ok(url)
}

pub(super) fn header_name(value: &str) -> Result<HeaderName, &'static str> {
    let name = super::http::header_name(value)?;
    if name.as_str() == "upgrade" || name.as_str().starts_with("sec-websocket-") {
        return Err("Cannot override an MCP WebSocket handshake header");
    }
    Ok(name)
}

pub(super) struct Remote {
    url: Url,
    headers: HeaderMap,
    helper: Option<Arc<Helper>>,
}

impl Remote {
    pub(super) fn new(url: Url, headers: Vec<(String, String)>) -> Result<Self, String> {
        let mut custom = HeaderMap::new();
        for (name, value) in headers {
            let name = header_name(&name)?;
            let mut value = HeaderValue::from_str(&value)
                .map_err(|_| format!("Invalid MCP WebSocket header value for {name}"))?;
            value.set_sensitive(true);
            custom.insert(name, value);
        }
        Ok(Self {
            url,
            headers: custom,
            helper: None,
        })
    }

    pub(super) fn with_helper(mut self, helper: Option<Arc<Helper>>) -> Self {
        self.helper = helper;
        self
    }

    async fn request(&self) -> io::Result<Request<()>> {
        let mut request = self
            .url
            .as_str()
            .into_client_request()
            .map_err(wire_error)?;
        request.headers_mut().extend(self.headers.clone());
        if let Some(helper) = &self.helper
            && let Some(headers) = helper.resolve().await?
        {
            request.headers_mut().extend(headers);
        }
        request
            .headers_mut()
            .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("mcp"));
        Ok(request)
    }

    async fn upgrade<S>(request: Request<()>, stream: S) -> io::Result<WebSocketTransport>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let limits = WebSocketConfig::default()
            .max_message_size(Some(REMOTE_MESSAGE_LIMIT))
            .max_frame_size(Some(REMOTE_MESSAGE_LIMIT));
        let (socket, _) = client_async_tls_with_config(request, stream, Some(limits), None)
            .await
            .map_err(wire_error)?;
        Ok(WebSocketTransport::start(socket))
    }
}

impl Connector for Remote {
    fn reconnect_mode(&self) -> ReconnectMode {
        ReconnectMode::WebSocket
    }

    fn open(&self) -> IoFuture<'_, Box<dyn Transport>> {
        Box::pin(async {
            let request = self.request().await?;
            let host = self
                .url
                .host_str()
                .expect("validated WebSocket host")
                .trim_matches(['[', ']']);
            let port = self
                .url
                .port_or_known_default()
                .expect("validated WebSocket port");
            let stream = TcpStream::connect((host, port)).await?;
            Ok(Box::new(Self::upgrade(request, stream).await?) as Box<dyn Transport>)
        })
    }
}

type Write = (Message, oneshot::Sender<io::Result<()>>);

struct WebSocketTransport {
    outgoing: mpsc::Sender<Write>,
    incoming: mpsc::Receiver<io::Result<Value>>,
    notifications: watch::Sender<Option<ServerNotifications>>,
    ended: Arc<AtomicBool>,
    responses: ResponseRouter,
    task: JoinHandle<()>,
}

impl WebSocketTransport {
    fn start<S>(socket: WebSocketStream<S>) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (outgoing, writes) = mpsc::channel(8);
        let (reads, incoming) = mpsc::channel(8);
        let (notifications, handler) = watch::channel(None);
        let ended = Arc::new(AtomicBool::new(false));
        let socket_ended = ended.clone();
        let responses = ResponseRouter::default();
        let routes = responses.clone();
        let task = tokio::spawn(async move {
            if let Err(error) = run_socket(socket, writes, &reads, handler.clone(), &routes).await {
                routes.close(&error);
                socket_ended.store(true, Ordering::SeqCst);
                if let Some(handler) = handler.borrow().as_ref() {
                    handler.disconnected();
                }
                let _ = reads.send(Err(error)).await;
            }
        });
        Self {
            outgoing,
            incoming,
            notifications,
            ended,
            responses,
            task,
        }
    }
}

impl Drop for WebSocketTransport {
    fn drop(&mut self) {
        self.responses.close(&closed());
        self.task.abort();
    }
}

impl Transport for WebSocketTransport {
    fn send(&mut self, message: Value) -> IoFuture<'_, ()> {
        Box::pin(send_text(&self.outgoing, message))
    }

    fn fork(&self) -> Option<Box<dyn Transport>> {
        let outgoing = self.outgoing.clone();
        Some(Box::new(RoutedTransport::new(
            &self.responses,
            move |message| {
                let outgoing = outgoing.clone();
                Box::pin(async move { send_text(&outgoing, message).await })
            },
        )))
    }

    fn receive(&mut self) -> IoFuture<'_, Value> {
        Box::pin(async { self.incoming.recv().await.unwrap_or_else(|| Err(closed())) })
    }

    fn can_receive_while_responding(&self) -> bool {
        true
    }

    fn set_notifications(&mut self, handler: ServerNotifications) {
        self.notifications.send_replace(Some(handler.clone()));
        if self.ended.load(Ordering::SeqCst) {
            handler.disconnected();
        }
    }
}

async fn send_text(outgoing: &mpsc::Sender<Write>, message: Value) -> io::Result<()> {
    let text = message.to_string();
    if text.len() > REMOTE_MESSAGE_LIMIT {
        return Err(too_large());
    }
    let (sent, delivered) = oneshot::channel();
    outgoing
        .send((Message::Text(text.into()), sent))
        .await
        .map_err(|_| io::Error::new(ErrorKind::NotConnected, "MCP WebSocket is closed"))?;
    delivered.await.map_err(|_| closed())?
}

async fn run_socket<S>(
    mut socket: WebSocketStream<S>,
    mut writes: mpsc::Receiver<Write>,
    reads: &mpsc::Sender<io::Result<Value>>,
    handler: watch::Receiver<Option<ServerNotifications>>,
    responses: &ResponseRouter,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        tokio::select! {
            write = writes.recv() => {
                let Some((message, sent)) = write else { return Ok(()) };
                let result = socket.send(message).await.map_err(wire_error);
                let failed = result.is_err();
                let _ = sent.send(result);
                if failed {
                    return Err(closed());
                }
            }
            frame = socket.next() => {
                match frame.ok_or_else(closed)?.map_err(wire_error)? {
                    Message::Text(text) => {
                        let message: Value = serde_json::from_str(&text).map_err(|_| {
                            io::Error::new(ErrorKind::InvalidData, "Invalid MCP WebSocket JSON-RPC message")
                        })?;
                        if message["jsonrpc"] == "2.0" && message["method"].is_string() {
                            if message.get("id").is_none() {
                                let handler = handler.borrow().clone();
                                if let Some(handler) = handler {
                                    handler.receive(&message).await;
                                }
                                continue;
                            }
                            if message["method"] == "ping" && let Some(reply) = respond_to_server(&message, None).await {
                                let socket = &mut socket;
                                reply.send_with(|value| async move {
                                    socket.send(Message::Text(value.to_string().into())).await.map_err(wire_error)
                                }).await?;
                                continue;
                            }
                            let reply = handler.borrow().as_ref().and_then(|handler| handler.roots_reply(&message));
                            if let Some(reply) = reply {
                                socket.send(Message::Text(reply.to_string().into())).await.map_err(wire_error)?;
                                continue;
                            }
                        }
                        if let Some(message) = responses.route(message)? {
                            reads.try_send(Ok(message)).map_err(|_| io::Error::other("MCP WebSocket receive queue is unavailable"))?;
                        }
                    }
                    Message::Ping(_) => socket.flush().await.map_err(wire_error)?,
                    Message::Pong(_) => (),
                    Message::Close(_) => {
                        let _ = socket.flush().await;
                        return Err(closed());
                    }
                    _ => return Err(io::Error::new(ErrorKind::InvalidData, "MCP WebSocket requires text messages")),
                }
            }
        }
    }
}

fn closed() -> io::Error {
    io::Error::new(ErrorKind::UnexpectedEof, "MCP WebSocket closed")
}

fn too_large() -> io::Error {
    io::Error::new(
        ErrorKind::InvalidData,
        MessageTooLarge("MCP WebSocket message exceeds 16 MiB"),
    )
}

fn wire_error(error: WebSocketError) -> io::Error {
    match error {
        WebSocketError::Capacity(_) => too_large(),
        WebSocketError::ConnectionClosed | WebSocketError::AlreadyClosed => closed(),
        WebSocketError::Io(error) => io::Error::new(error.kind(), "MCP WebSocket transport failed"),
        WebSocketError::Http(response) => {
            let status = response.status();
            if status.as_u16() == 401 {
                return io::Error::new(
                    ErrorKind::PermissionDenied,
                    AuthenticationError {
                        http_status: status.as_u16(),
                        action: AuthenticationAction::Authenticate,
                        scope: None,
                    },
                );
            }
            let kind = if status.is_server_error() {
                ErrorKind::ConnectionAborted
            } else {
                ErrorKind::Other
            };
            io::Error::new(
                kind,
                format!("MCP WebSocket returned HTTP {}", status.as_u16()),
            )
        }
        _ => io::Error::other("MCP WebSocket connection failed"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use noa_code_core::{Tool, ToolContext};
    use noa_code_tools::{PermissionMode, PermissionRules, mcp::Discovered};
    use serde_json::json;
    use tokio::io::{DuplexStream, duplex};
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{
        Callback, ErrorResponse, Request, Response,
    };

    use super::*;

    struct MemoryConnector(Remote, Mutex<VecDeque<DuplexStream>>, ReconnectMode);

    impl Connector for MemoryConnector {
        fn reconnect_mode(&self) -> ReconnectMode {
            self.2
        }

        fn open(&self) -> IoFuture<'_, Box<dyn Transport>> {
            let stream = self.1.lock().unwrap().pop_front();
            Box::pin(async move {
                let request = self.0.request().await?;
                let stream = stream.ok_or_else(|| {
                    io::Error::new(ErrorKind::ConnectionRefused, "fixture exhausted")
                })?;
                Ok(Box::new(Remote::upgrade(request, stream).await?) as Box<dyn Transport>)
            })
        }
    }

    struct Handshake;

    impl Callback for Handshake {
        fn on_request(
            self,
            request: &Request,
            mut response: Response,
        ) -> Result<Response, ErrorResponse> {
            assert_eq!(
                request.uri().path_and_query().unwrap().as_str(),
                "/mcp?version=1"
            );
            assert_eq!(
                request.headers()["authorization"],
                "Bearer synthetic-fixture"
            );
            assert_eq!(request.headers()["x-static"], "fixture");
            assert_eq!(request.headers()[SEC_WEBSOCKET_PROTOCOL], "mcp");
            response
                .headers_mut()
                .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("mcp"));
            Ok(response)
        }
    }

    async fn receive(socket: &mut WebSocketStream<DuplexStream>) -> Value {
        let Message::Text(text) = socket.next().await.unwrap().unwrap() else {
            panic!("expected an MCP JSON-RPC text message");
        };
        serde_json::from_str(&text).unwrap()
    }

    async fn send(socket: &mut WebSocketStream<DuplexStream>, message: Value) {
        socket
            .send(Message::Text(message.to_string().into()))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn websocket_receive_enforces_the_remote_message_limit() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let (client, server) = duplex(128 * 1024);
            let prefix = r#"{"jsonrpc":"2.0","id":1,"result":{"text":""#;
            let suffix = r#""}}"#;
            let payload_len = REMOTE_MESSAGE_LIMIT - prefix.len() - suffix.len();
            let sender = tokio::spawn(async move {
                let mut socket = accept_hdr_async(server, Handshake).await.unwrap();
                let limit = format!("{prefix}{}{suffix}", "a".repeat(payload_len));
                socket.send(Message::Text(limit.into())).await.unwrap();
                let too_large = format!("{prefix}{}{suffix}", "b".repeat(payload_len + 1));
                let _ = socket.send(Message::Text(too_large.into())).await;
            });
            let remote = Remote::new(
                endpoint("ws://fixture.invalid/mcp?version=1").unwrap(),
                vec![
                    ("Authorization".into(), "Bearer synthetic-fixture".into()),
                    ("X-Static".into(), "fixture".into()),
                ],
            )
            .unwrap();
            let mut transport = Remote::upgrade(remote.request().await.unwrap(), client)
                .await
                .unwrap();
            let result = transport.receive().await.unwrap();
            assert_eq!(
                result["result"]["text"].as_str().unwrap().len(),
                payload_len
            );
            let error = transport.receive().await.unwrap_err();
            assert!(
                error
                    .get_ref()
                    .is_some_and(|error| error.is::<MessageTooLarge>())
            );
            drop(transport);
            sender.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn websocket_routes_idle_tool_changes_and_pings_and_enforces_permissions() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (client, server) = duplex(16 * 1024);
            let (ready, idle_pings) = oneshot::channel();
            let (notify, notify_after_call) = oneshot::channel();
            let server = tokio::spawn(async move {
                let mut socket = accept_hdr_async(server, Handshake).await.unwrap();
                let initialize = receive(&mut socket).await;
                assert_eq!(initialize["method"], "initialize");
                send(&mut socket, json!({"jsonrpc":"2.0","id":initialize["id"],"result":{
                    "protocolVersion":"2024-11-05","capabilities":{"tools":{"listChanged":true}},"serverInfo":{"name":"Example","version":"1"}
                }})).await;
                assert_eq!(receive(&mut socket).await["method"], "notifications/initialized");
                let tools = receive(&mut socket).await;
                assert_eq!(tools["method"], "tools/list");
                send(&mut socket, json!({"jsonrpc":"2.0","id":tools["id"],"result":{"tools":[
                    {"name":"echo","description":"Echo a phrase","annotations":{"readOnlyHint":true},"inputSchema":{"type":"object"}},
                    {"name":"blocked","description":"Restricted tool","inputSchema":{"type":"object"}}
                ]}})).await;
                socket.send(Message::Ping(vec![42].into())).await.unwrap();
                assert_eq!(socket.next().await.unwrap().unwrap(), Message::Pong(vec![42].into()));
                send(&mut socket, json!({"jsonrpc":"2.0","id":"idle-ping","method":"ping"})).await;
                assert_eq!(receive(&mut socket).await, json!({"jsonrpc":"2.0","id":"idle-ping","result":{}}));
                ready.send(()).unwrap();
                let first = receive(&mut socket).await;
                let second = receive(&mut socket).await;
                assert_eq!(first["method"], "tools/call");
                assert_eq!(second["method"], "tools/call");
                assert_ne!(first["id"], second["id"]);
                assert_eq!(first["params"], json!({"name":"echo","arguments":{"value":"hello"}}));
                assert_eq!(second["params"], json!({"name":"echo","arguments":{"value":"world"}}));
                for call in [second, first] {
                    send(&mut socket, json!({"jsonrpc":"2.0","id":call["id"],"result":{"content":[
                        {"type":"text","text":call["params"]["arguments"]["value"]}
                    ]}})).await;
                }
                notify_after_call.await.unwrap();
                send(&mut socket, json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"})).await;
                let refresh = receive(&mut socket).await;
                assert_eq!(refresh["method"], "tools/list");
                send(&mut socket, json!({"jsonrpc":"2.0","id":refresh["id"],"result":{"tools":[
                    {"name":"replacement","inputSchema":{"type":"object"}}
                ]}})).await;
            });
            use crate::mcp::{Definition, RemoteKind, headers};
            let workspace = noa_code_tools::tempdir().unwrap();
            let url = "ws://example.invalid/mcp?version=1";
            let definition = Definition::new(json!({
                "type":"ws","url":url,
                "headersHelper":r#"printf '{"authorization":"Bearer synthetic-fixture"}'"#,
            }), "dynamic", false).unwrap();
            let helper = Helper::configured(
                &definition,
                RemoteKind::WebSocket,
                "fixture",
                url,
                workspace.path(),
                headers::Scope { config_home: None, trust_file: None, warn_untrusted: false },
            ).unwrap();
            let remote = Remote::new(endpoint(url).unwrap(), vec![
                ("Authorization".into(), "Bearer old-fixture".into()),
                ("X-Static".into(), "fixture".into()),
            ]).unwrap().with_helper(helper);
            let discovery = Discovered::open("fixture", Box::new(MemoryConnector(remote, Mutex::new([client].into()), ReconnectMode::Manual)), None).await.unwrap();
            idle_pings.await.unwrap();
            let cx = ToolContext { cwd: std::env::current_dir().unwrap() };
            let mut rules = PermissionRules::default();
            rules.add_settings(&cx.cwd, &cx.cwd, false, json!({"permissions":{"deny":["mcp__fixture__blocked"]}}).as_object().unwrap()).unwrap();
            let rules = Arc::new(rules);
            let control = discovery.connection_control();
            let mut tool_updates = control.inventory_updates();
            let tools = discovery.into_tools(&rules, PermissionMode::Full, |_| true);
            assert!(!tools.iter().any(|tool| tool.spec().name == "mcp__fixture__blocked"));
            let echo = tools.iter().find(|tool| tool.spec().name == "mcp__fixture__echo").unwrap();
            let (first, second) = tokio::join!(
                echo.run(json!({"value":"hello"}), &cx),
                echo.run(json!({"value":"world"}), &cx),
            );
            assert!(!first.is_error && !second.is_error, "{first:?} {second:?}");
            assert_eq!(first.content, "hello");
            assert_eq!(second.content, "world");
            notify.send(()).unwrap();
            tool_updates.changed().await.unwrap();
            assert!(!echo.available());
            assert!(control.callable_tool("mcp__fixture__replacement", &rules, PermissionMode::Full, |_| true).is_some());
            server.await.unwrap();
        }).await.unwrap();
    }

    #[tokio::test]
    async fn websocket_recovers_from_idle_and_inflight_disconnects() {
        for in_flight in [false, true] {
            tokio::time::timeout(Duration::from_secs(6), async {
                let (client, first) = duplex(16 * 1024);
                let (replacement, second) = duplex(16 * 1024);
                let (disconnect, drop_idle) = oneshot::channel();
                let (finish, stay_connected) = oneshot::channel();
                let fixture = tokio::spawn(async move {
                    let mut first = accept_mcp(first).await.unwrap();
                    advertise(&mut first, "old", "1").await;
                    if in_flight {
                        assert_eq!(receive(&mut first).await["method"], "tools/call");
                    } else {
                        drop_idle.await.unwrap();
                    }
                    first.close(None).await.unwrap();
                    drop(first);

                    let mut second = accept_mcp(second).await.unwrap();
                    advertise(&mut second, "new", "2").await;
                    let call = receive(&mut second).await;
                    assert_eq!(call["method"], "tools/call");
                    assert_eq!(call["params"]["name"], "new");
                    send(
                        &mut second,
                        json!({"jsonrpc":"2.0","id":call["id"],"result":{
                            "content":[{"type":"text","text":"recovered"}],
                        }}),
                    )
                    .await;
                    stay_connected.await.unwrap();
                });
                let remote =
                    Remote::new(endpoint("ws://example.invalid/mcp").unwrap(), vec![]).unwrap();
                let discovery = Discovered::open(
                    "fixture",
                    Box::new(MemoryConnector(
                        remote,
                        Mutex::new([client, replacement].into()),
                        ReconnectMode::WebSocket,
                    )),
                    None,
                )
                .await
                .unwrap();
                let control = discovery.connection_control();
                let mut changed = control.inventory_updates();
                let rules = Arc::default();
                let old = control
                    .callable_tool("mcp__fixture__old", &rules, PermissionMode::Full, |_| false)
                    .unwrap();
                let cx = ToolContext {
                    cwd: std::env::current_dir().unwrap(),
                };
                if in_flight {
                    assert!(old.run(json!({}), &cx).await.is_error);
                } else {
                    disconnect.send(()).unwrap();
                }
                changed.changed().await.unwrap();
                assert_eq!(control.recovery_status().unwrap().state, "pending");
                assert!(!old.available());
                while control.recovery_status().is_some() {
                    changed.changed().await.unwrap();
                }
                assert_eq!(control.server_info().unwrap()["version"], "2");
                assert!(!old.available());
                let new = control
                    .callable_tool("mcp__fixture__new", &rules, PermissionMode::Full, |_| false)
                    .unwrap();
                assert_eq!(new.run(json!({}), &cx).await.content, "recovered");
                finish.send(()).unwrap();
                fixture.await.unwrap();
            })
            .await
            .unwrap();
        }
    }

    async fn advertise(socket: &mut WebSocketStream<DuplexStream>, name: &str, version: &str) {
        let initialize = receive(socket).await;
        assert_eq!(initialize["method"], "initialize");
        send(
            socket,
            json!({"jsonrpc":"2.0","id":initialize["id"],"result":{
                "protocolVersion":"2024-11-05","capabilities":{"tools":{}},
                "serverInfo":{"name":"Fixture","version":version},
            }}),
        )
        .await;
        assert_eq!(receive(socket).await["method"], "notifications/initialized");
        let tools = receive(socket).await;
        assert_eq!(tools["method"], "tools/list");
        send(
            socket,
            json!({"jsonrpc":"2.0","id":tools["id"],"result":{
                "tools":[{"name":name,"inputSchema":{"type":"object"}}],
            }}),
        )
        .await;
    }

    #[tokio::test]
    async fn retiring_a_server_cancels_a_pending_websocket_reconnect() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (client, first) = duplex(16 * 1024);
            let (replacement, second) = duplex(16 * 1024);
            let (disconnect, drop_idle) = oneshot::channel();
            let fixture = tokio::spawn(async move {
                let mut first = accept_mcp(first).await.unwrap();
                advertise(&mut first, "old", "1").await;
                drop_idle.await.unwrap();
                first.close(None).await.unwrap();
            });
            let remote =
                Remote::new(endpoint("ws://example.invalid/mcp").unwrap(), vec![]).unwrap();
            let control = Discovered::open(
                "fixture",
                Box::new(MemoryConnector(
                    remote,
                    Mutex::new([client, replacement].into()),
                    ReconnectMode::WebSocket,
                )),
                None,
            )
            .await
            .unwrap()
            .connection_control();
            let mut changed = control.inventory_updates();
            disconnect.send(()).unwrap();
            changed.changed().await.unwrap();
            assert_eq!(control.recovery_status().unwrap().state, "pending");
            control.disconnect();
            fixture.await.unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(1200), accept_mcp(second))
                    .await
                    .is_err()
            );
            assert!(control.closed());
        })
        .await
        .unwrap();
    }

    async fn accept_mcp(
        stream: DuplexStream,
    ) -> Result<WebSocketStream<DuplexStream>, WebSocketError> {
        accept_hdr_async(stream, McpProtocol).await
    }

    struct McpProtocol;

    impl Callback for McpProtocol {
        fn on_request(
            self,
            _: &Request,
            mut response: Response,
        ) -> Result<Response, ErrorResponse> {
            response
                .headers_mut()
                .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("mcp"));
            Ok(response)
        }
    }
}
