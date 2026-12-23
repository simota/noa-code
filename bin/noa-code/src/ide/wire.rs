use std::collections::HashMap;
use std::io;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use noa_code_tools::{PermissionRules, mcp};
use reqwest::Url;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{Request, header::SEC_WEBSOCKET_PROTOCOL};
use tokio_tungstenite::tungstenite::protocol::{Message, WebSocketConfig};
use tokio_tungstenite::{WebSocketStream, client_async_with_config};

pub(super) use tokio_tungstenite::tungstenite::http::HeaderValue;

use super::{EditorState, Selection, diagnostic_uri, notebook_available, valid_notebook_input};

const AUTHORIZATION: &str = "x-claude-code-ide-authorization";
const FRAME_LIMIT: usize = 2 * 1024 * 1024;
const DIFF_REQUEST_PREFIX: &str = "noa-ide-diff-";

#[derive(Clone)]
pub(super) struct EditorChannel(mpsc::Sender<EditorRequest>);

enum EditorRequest {
    Mcp(Value),
    Open {
        id: String,
        arguments: Value,
        reply: oneshot::Sender<Value>,
    },
    Close {
        id: String,
        tab: String,
        close_tab: bool,
    },
}

pub(super) struct OpenDiff {
    channel: EditorChannel,
    id: String,
    tab: String,
    close_tab: bool,
    reply: Option<oneshot::Receiver<Value>>,
}

impl EditorChannel {
    pub(super) fn announce_connection(&self) -> bool {
        self.0
            .try_send(EditorRequest::Mcp(json!({
                "jsonrpc":"2.0","method":"ide_connected","params":{"pid":std::process::id()}
            })))
            .is_ok()
    }

    pub(super) async fn open(
        &self,
        identifier: &str,
        arguments: Value,
        tab: String,
        close_tab: bool,
    ) -> Option<OpenDiff> {
        let id = format!("{DIFF_REQUEST_PREFIX}{identifier}");
        let (reply, incoming) = oneshot::channel();
        self.0
            .send(EditorRequest::Open {
                id: id.clone(),
                arguments,
                reply,
            })
            .await
            .ok()?;
        Some(OpenDiff {
            channel: self.clone(),
            id,
            tab,
            close_tab,
            reply: Some(incoming),
        })
    }
}

impl OpenDiff {
    pub(super) async fn decision(mut self) -> Option<Value> {
        let result = self.reply.as_mut()?.await.ok();
        self.reply.take();
        result
    }
}

impl Drop for OpenDiff {
    fn drop(&mut self) {
        if self.reply.is_some() {
            let _ = self.channel.0.try_send(EditorRequest::Close {
                id: self.id.clone(),
                tab: self.tab.clone(),
                close_tab: self.close_tab,
            });
        }
    }
}

pub(super) struct Connector {
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) authorization: HeaderValue,
    pub(super) state: Arc<EditorState>,
    pub(super) cwd: PathBuf,
    pub(super) rules: Arc<PermissionRules>,
}

impl Connector {
    fn endpoint_url(&self) -> String {
        let host = self.host.trim();
        let host = if host.is_empty() { "127.0.0.1" } else { host };
        if host.contains(':') && !host.starts_with('[') {
            format!("ws://[{host}]:{}", self.port)
        } else {
            format!("ws://{host}:{}", self.port)
        }
    }

    fn request(&self) -> io::Result<Request<()>> {
        let mut request = self
            .endpoint_url()
            .into_client_request()
            .map_err(|_| io::Error::other("Invalid IDE WebSocket endpoint"))?;
        request
            .headers_mut()
            .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("mcp"));
        request
            .headers_mut()
            .insert(AUTHORIZATION, self.authorization.clone());
        Ok(request)
    }

    async fn upgrade<S>(&self, stream: S) -> io::Result<Transport>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let config = WebSocketConfig::default()
            .max_message_size(Some(FRAME_LIMIT))
            .max_frame_size(Some(FRAME_LIMIT));
        let (socket, _) = client_async_with_config(self.request()?, stream, Some(config))
            .await
            .map_err(|_| io::Error::other("IDE WebSocket handshake failed"))?;
        let (responses, incoming) = mpsc::channel(8);
        let (requests, incoming_requests) = mpsc::channel(8);
        let outgoing = EditorChannel(requests);
        self.state.start(outgoing.clone());
        let task = tokio::spawn(socket_loop(
            socket,
            incoming_requests,
            responses,
            self.state.clone(),
        ));
        Ok(Transport {
            outgoing,
            incoming,
            task,
            state: self.state.clone(),
            rules: self.rules.clone(),
            cwd: self.cwd.clone(),
            rejected: None,
            diagnostics: None,
        })
    }
}

impl mcp::Connector for Connector {
    fn open(&self) -> mcp::IoFuture<'_, Box<dyn mcp::Transport>> {
        Box::pin(async move {
            let host = self.host.trim();
            let stream = if host.is_empty() || host == "127.0.0.1" {
                TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).await?
            } else {
                let target = host.trim_start_matches('[').trim_end_matches(']');
                TcpStream::connect((target, self.port)).await?
            };
            Ok(Box::new(self.upgrade(stream).await?) as Box<dyn mcp::Transport>)
        })
    }

    fn tools_only(&self) -> bool {
        true
    }

    fn tool_policy(&self, name: &str) -> mcp::ToolPolicy {
        match name {
            "getDiagnostics" => mcp::ToolPolicy::Default,
            "executeCode" if notebook_available(&self.rules) => mcp::ToolPolicy::Default,
            _ => mcp::ToolPolicy::Deny,
        }
    }
}

struct Transport {
    outgoing: EditorChannel,
    incoming: mpsc::Receiver<io::Result<Value>>,
    task: JoinHandle<()>,
    state: Arc<EditorState>,
    rules: Arc<PermissionRules>,
    cwd: PathBuf,
    rejected: Option<Value>,
    diagnostics: Option<DiagnosticsRequest>,
}

struct DiagnosticsRequest {
    id: u64,
    uri: Option<Url>,
}

impl DiagnosticsRequest {
    fn content(&self, result: &Value, cwd: &Path, rules: &PermissionRules) -> Option<String> {
        if result["isError"] == true {
            return None;
        }
        let [block] = result["content"].as_array()?.as_slice() else {
            return None;
        };
        if block["type"] != "text" {
            return None;
        }
        let mut files: Vec<Value> = serde_json::from_str(block["text"].as_str()?).ok()?;
        let allowed_uri = |value: &Value| {
            let raw = value.as_str().filter(|raw| raw.starts_with("file:"))?;
            diagnostic_uri(raw, cwd, rules)
        };
        files.retain_mut(|file| {
            let Some(uri) = allowed_uri(&file["uri"]) else {
                return false;
            };
            if self.uri.as_ref().is_some_and(|requested| requested != &uri) {
                return false;
            }
            let Some(diagnostics) = file["diagnostics"].as_array_mut() else {
                return false;
            };
            for diagnostic in diagnostics {
                if let Some(related) = diagnostic.get_mut("relatedInformation") {
                    if let Some(locations) = related.as_array_mut() {
                        locations.retain(|info| allowed_uri(&info["location"]["uri"]).is_some());
                    } else {
                        *related = Value::Null;
                    }
                }
            }
            true
        });
        serde_json::to_string(&files).ok()
    }
}

impl Transport {
    fn prepare_diagnostics(&mut self, message: &mut Value) -> Result<(), &'static str> {
        let arguments = message["params"]["arguments"]
            .as_object()
            .filter(|fields| fields.keys().all(|key| key == "uri"))
            .ok_or("IDE diagnostics accept only an optional file URI.")?;
        let uri = if let Some(value) = arguments.get("uri") {
            let uri = value
                .as_str()
                .and_then(|raw| diagnostic_uri(raw, &self.cwd, &self.rules))
                .ok_or("IDE diagnostics require a readable workspace file.")?;
            message["params"]["arguments"]["uri"] = json!(uri.as_str());
            Some(uri)
        } else {
            None
        };
        self.diagnostics = Some(DiagnosticsRequest {
            id: message["id"].as_u64().expect("MCP request ID"),
            uri,
        });
        Ok(())
    }
}

fn text_result(text: &str, is_error: bool) -> Value {
    json!({"isError":is_error,"content":[{"type":"text","text":text}]})
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.task.abort();
        self.state.close();
    }
}

impl mcp::Transport for Transport {
    fn send(&mut self, mut message: Value) -> mcp::IoFuture<'_, ()> {
        Box::pin(async move {
            if message["method"] == "tools/call" {
                let name = message["params"]["name"].as_str();
                let arguments = &message["params"]["arguments"];
                let rejection = match name {
                    Some("getDiagnostics") => self.prepare_diagnostics(&mut message).err(),
                    Some("executeCode") if !notebook_available(&self.rules) => {
                        Some("IDE notebook execution is unavailable with the active permissions.")
                    }
                    Some("executeCode") if !valid_notebook_input(arguments) => {
                        Some("IDE notebook execution requires a nonempty code string.")
                    }
                    Some("executeCode") if message.to_string().len() > FRAME_LIMIT => {
                        Some("IDE notebook code exceeds the maximum request size.")
                    }
                    Some("executeCode") => None,
                    _ => Some("Unsupported IDE tool."),
                };
                if let Some(reason) = rejection {
                    self.rejected = Some(json!({"jsonrpc":"2.0","id":message["id"],
                        "result":text_result(reason, true)}));
                    return Ok(());
                }
            }
            self.outgoing
                .0
                .send(EditorRequest::Mcp(message))
                .await
                .map_err(|_| closed())
        })
    }

    fn receive(&mut self) -> mcp::IoFuture<'_, Value> {
        Box::pin(async move {
            if let Some(reply) = self.rejected.take() {
                return Ok(reply);
            }
            let mut reply = self
                .incoming
                .recv()
                .await
                .unwrap_or_else(|| Err(closed()))?;
            if reply.get("method").is_none()
                && self
                    .diagnostics
                    .as_ref()
                    .is_some_and(|request| reply["id"].as_u64() == Some(request.id))
            {
                let request = self
                    .diagnostics
                    .take()
                    .expect("pending diagnostics request");
                let result = match request.content(&reply["result"], &self.cwd, &self.rules) {
                    Some(content) => text_result(&content, false),
                    None => text_result("The editor did not return usable file diagnostics.", true),
                };
                reply = json!({"jsonrpc":reply["jsonrpc"],"id":request.id,"result":result});
            }
            Ok(reply)
        })
    }
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "IDE WebSocket closed")
}

async fn socket_loop<S>(
    mut socket: WebSocketStream<S>,
    mut editor_requests: mpsc::Receiver<EditorRequest>,
    responses: mpsc::Sender<io::Result<Value>>,
    state: Arc<EditorState>,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut pending_diffs = HashMap::new();
    loop {
        tokio::select! {
            request = editor_requests.recv() => {
                let Some(request) = request else { break };
                let outgoing = match request {
                    EditorRequest::Mcp(message) => message.to_string(),
                    EditorRequest::Open { id, arguments, reply } => {
                        let request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
                            "params":{"name":"openDiff","arguments":arguments}}).to_string();
                        if request.len() > FRAME_LIMIT {
                            continue;
                        }
                        pending_diffs.insert(id, reply);
                        request
                    }
                    EditorRequest::Close { id, tab, close_tab } => {
                        if pending_diffs.remove(&id).is_none() {
                            continue;
                        }
                        if close_tab {
                            json!({"jsonrpc":"2.0","id":format!("{id}-close"),"method":"tools/call",
                                "params":{"name":"close_tab","arguments":{"tab_name":tab}}}).to_string()
                        } else {
                            json!({"jsonrpc":"2.0","method":"notifications/cancelled",
                                "params":{"requestId":id}}).to_string()
                        }
                    }
                };
                if socket.send(Message::Text(outgoing.into())).await.is_err() {
                    break;
                }
            }
            incoming = socket.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        let value: Value = match serde_json::from_str(&text) {
                            Ok(value) => value,
                            Err(_) => {
                                let error = io::Error::new(io::ErrorKind::InvalidData, "Invalid IDE JSON-RPC message");
                                let _ = responses.send(Err(error)).await;
                                break;
                            }
                        };
                        if value["jsonrpc"] == "2.0" && value.get("id").is_none() {
                            match value["method"].as_str() {
                                Some("selection_changed") => state.update(Selection::from_notice(&value["params"])),
                                Some("at_mentioned") => state.mention(&value["params"]),
                                _ => {}
                            }
                            continue;
                        }
                        if let Some(id) = value["id"].as_str().filter(|id| id.starts_with(DIFF_REQUEST_PREFIX)) {
                            if let Some(reply) = pending_diffs.remove(id) {
                                let _ = reply.send(value);
                            }
                            continue;
                        }
                        if responses.send(Ok(value)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(_))) => {
                        if socket.flush().await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    _ => {}
                }
            }
        }
    }
    state.close();
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use noa_code_agent::{ToolInterceptor, ToolInvocation, ToolPreparation};
    use noa_code_core::ToolContext;
    use noa_code_tools::PermissionMode;
    use tokio::io::{DuplexStream, duplex};
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{
        Callback, ErrorResponse, Request, Response,
    };

    use super::*;

    struct MemoryConnector {
        connector: Connector,
        stream: Mutex<Option<DuplexStream>>,
    }

    struct EditorHandshake;

    impl Callback for EditorHandshake {
        fn on_request(
            self,
            request: &Request,
            mut response: Response,
        ) -> Result<Response, ErrorResponse> {
            assert_eq!(request.headers()[AUTHORIZATION], "synthetic-ide-token");
            assert_eq!(request.headers()[SEC_WEBSOCKET_PROTOCOL], "mcp");
            response
                .headers_mut()
                .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("mcp"));
            Ok(response)
        }
    }

    impl mcp::Connector for MemoryConnector {
        fn open(&self) -> mcp::IoFuture<'_, Box<dyn mcp::Transport>> {
            let stream = self.stream.lock().unwrap().take().unwrap();
            Box::pin(async move {
                Ok(Box::new(self.connector.upgrade(stream).await?) as Box<dyn mcp::Transport>)
            })
        }

        fn tools_only(&self) -> bool {
            true
        }

        fn tool_policy(&self, name: &str) -> mcp::ToolPolicy {
            mcp::Connector::tool_policy(&self.connector, name)
        }
    }

    #[tokio::test]
    async fn ide_websocket_authenticates_and_shares_workspace_diagnostics() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let root = noa_code_tools::tempdir_in("/tmp").unwrap();
            let cwd = root.path().join("project");
            std::fs::create_dir(&cwd).unwrap();
            let file = cwd.join("my lib.rs");
            let other = cwd.join("other.rs");
            let denied = cwd.join("restricted.rs");
            let outside = root.path().join("outside.rs");
            let linked = cwd.join("linked.rs");
            for path in [&file, &other, &denied, &outside] {
                std::fs::write(path, "fn example() {}\n").unwrap();
            }
            std::os::unix::fs::symlink(&outside, &linked).unwrap();
            let uri = Url::from_file_path(&file).unwrap();
            let other_uri = Url::from_file_path(&other).unwrap();
            let denied_uri = Url::from_file_path(&denied).unwrap();
            let outside_uri = Url::from_file_path(&outside).unwrap();
            let linked_uri = Url::from_file_path(&linked).unwrap();
            let editor_file = file.clone();
            let (client, server) = duplex(32 * 1024);
            let endpoint = tokio::spawn(async move {
                let mut editor = accept_hdr_async(server, EditorHandshake).await.unwrap();
                let initialize = receive(&mut editor).await;
                assert_eq!(initialize["method"], "initialize");
                reply(&mut editor, &initialize, json!({
                    "protocolVersion":"2024-11-05", "capabilities":{"tools":{}},
                    "serverInfo":{"name":"Fixture Editor","version":"1"}
                })).await;
                assert_eq!(receive(&mut editor).await["method"], "notifications/initialized");
                let list = receive(&mut editor).await;
                assert_eq!(list["method"], "tools/list");
                send(&mut editor, json!({
                    "jsonrpc":"2.0","method":"selection_changed",
                    "params":{"filePath":editor_file,"text":"fn example() {}\n",
                        "selection":{"start":{"line":0,"character":0},
                            "end":{"line":1,"character":0},"isEmpty":false}}
                })).await;
                reply(&mut editor, &list, json!({"tools":[
                    {"name":"getDiagnostics","description":"Editor diagnostics","inputSchema":{"type":"object"}},
                    {"name":"runCommand","description":"IDE-only tool","inputSchema":{"type":"object"}}
                ]})).await;
                let rows = json!([
                    {"uri":uri.as_str(),"diagnostics":[{
                        "message":"First warning","relatedInformation":[
                            {"location":{"uri":other_uri.as_str()},"message":"Visible relation"},
                            {"location":{"uri":denied_uri.as_str()},"message":"Denied relation"},
                        ]
                    }]},
                    {"uri":other_uri.as_str(),"diagnostics":[{"message":"Second warning"}]},
                    {"uri":denied_uri.as_str(),"diagnostics":[{"message":"Denied file result"}]},
                    {"uri":outside_uri.as_str(),"diagnostics":[{"message":"Outside file result"}]},
                    {"uri":linked_uri.as_str(),"diagnostics":[{"message":"Outside link result"}]},
                    {"uri":"untitled:Buffer","diagnostics":[{"message":"Unsaved file result"}]},
                ]);
                for expected in [json!({"uri":uri.as_str()}), json!({})] {
                    let call = receive(&mut editor).await;
                    assert_eq!(call["method"], "tools/call");
                    assert_eq!(call["params"]["name"], "getDiagnostics");
                    assert_eq!(call["params"]["arguments"], expected);
                    let mut result = text_result(&rows.to_string(), false);
                    result["structuredContent"] = rows.clone();
                    reply(&mut editor, &call, result).await;
                }
                let call = receive(&mut editor).await;
                assert_eq!(call["params"]["arguments"], json!({}));
                reply(&mut editor, &call, text_result("Unexpected editor text", false)).await;
            });
            let state = Arc::new(EditorState::default());
            let mut rules = PermissionRules::default();
            rules.add_settings(&cwd, &cwd, false, json!({"permissions":{
                "deny":["Read(./restricted.rs)"]
            }}).as_object().unwrap()).unwrap();
            let rules = Arc::new(rules);
            let discovery = mcp::Discovered::open("ide", Box::new(MemoryConnector {
                connector: Connector {
                    host: "127.0.0.1".into(),
                    port: 20001,
                    authorization: HeaderValue::from_static("synthetic-ide-token"),
                    state: state.clone(),
                    rules: rules.clone(),
                    cwd: cwd.clone(),
                },
                stream: Mutex::new(Some(client)),
            }), None).await.unwrap();
            let tools = discovery.into_tools(&rules, PermissionMode::Full, |_| true);
            let diagnostics = tools.iter().find(|tool| tool.spec().name == super::super::DIAGNOSTICS).unwrap();
            let executed = tools.iter().find(|tool| tool.spec().name == "mcp__ide__runCommand").unwrap();
            assert!(!executed.available());
            let selection = state.selection().unwrap();
            assert_eq!(selection.text, "fn example() {}\n");
            assert_eq!(super::super::context_notice(&selection.context(&cwd)).as_deref(),
                Some("Selected 1 line from my lib.rs"));
            let cx = ToolContext { cwd };
            for input in [json!({"uri":outside}), json!({"uri":denied}), json!({"uri":null})] {
                let denied = diagnostics.run(input, &cx).await;
                assert!(denied.is_error, "{denied:?}");
                assert!(denied.content.contains("readable workspace file"));
            }
            for (input, count) in [(json!({"uri":file}), 1), (json!({}), 2)] {
                let result = diagnostics.run(input, &cx).await;
                assert!(!result.is_error, "{result:?}");
                let files: Vec<Value> = serde_json::from_str(&result.content).unwrap();
                assert_eq!(files.len(), count);
                assert_eq!(files[0]["diagnostics"][0]["message"], "First warning");
                let related = files[0]["diagnostics"][0]["relatedInformation"].as_array().unwrap();
                assert_eq!(related.len(), 1);
                assert_eq!(related[0]["message"], "Visible relation");
                if count == 2 {
                    assert_eq!(files[1]["diagnostics"][0]["message"], "Second warning");
                }
            }
            let invalid = diagnostics.run(json!({}), &cx).await;
            assert!(invalid.is_error, "{invalid:?}");
            assert_eq!(invalid.content, "The editor did not return usable file diagnostics.");
            endpoint.await.unwrap();
        }).await.unwrap();
    }

    #[tokio::test]
    async fn ide_notebook_uses_mcp_permissions_and_returns_the_editor_decision() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let root = noa_code_tools::tempdir_in("/tmp").unwrap();
            let cwd = root.path().canonicalize().unwrap();
            let (client, server) = duplex(32 * 1024);
            let editor = tokio::spawn(async move {
                let mut socket = accept_hdr_async(server, EditorHandshake).await.unwrap();
                let init = receive(&mut socket).await;
                reply(&mut socket, &init, json!({
                    "protocolVersion":"2024-11-05", "capabilities":{"tools":{}},
                    "serverInfo":{"name":"Fixture Editor","version":"1"}
                })).await;
                assert_eq!(receive(&mut socket).await["method"], "notifications/initialized");
                let list = receive(&mut socket).await;
                reply(&mut socket, &list, json!({"tools":[{
                    "name":"executeCode","description":"Propose a cell",
                    "inputSchema":{"type":"object","properties":{"code":{"type":"string"}},"required":["code"]},
                    "_meta":{"anthropic/requiresUserInteraction":true}
                }]})).await;
                assert_eq!(receive(&mut socket).await["method"], "ide_connected");
                for (code, output, error) in [("print(2 + 3)", "5\n", false), ("print(8)", "Cancelled in the editor", true)] {
                    let call = receive(&mut socket).await;
                    assert_eq!(call["method"], "tools/call");
                    assert_eq!(call["params"], json!({"name":"executeCode","arguments":{"code":code}}));
                    reply(&mut socket, &call, json!({"content":[{"type":"text","text":output}],"isError":error})).await;
                }
            });
            let state = Arc::new(EditorState::default());
            let rules = Arc::new(PermissionRules::default());
            let mode = PermissionMode::WorkspaceWrite;
            let discovery = mcp::Discovered::open("ide", Box::new(MemoryConnector {
                connector: Connector {
                    host: "127.0.0.1".into(),
                    port: 20001,
                    authorization: HeaderValue::from_static("synthetic-ide-token"),
                    state: state.clone(),
                    rules: rules.clone(),
                    cwd: cwd.clone(),
                },
                stream: Mutex::new(Some(client)),
            }), None).await.unwrap();
            let ide = super::super::Session::new(None, &crate::mcp::ServerSettings::default(), rules.clone(), mode, |_| false);
            let connection = ide.connected("Fixture Editor".into(), 20001, state, discovery);
            assert_eq!(ide.activate(connection).as_deref(), Some("Fixture Editor"));
            let tool = ide.tools().find(|tool| tool.spec().name == super::super::EXECUTE_CODE).unwrap();
            let cx = ToolContext { cwd };
            assert!(tool.available());
            assert_eq!(ide.tool_requires_user_interaction(super::super::EXECUTE_CODE), Some(true));
            assert!(tool.run(json!({"code":" "}), &cx).await.is_error);
            let denied = tool.run(json!({"code":"denied locally"}), &cx).await;
            assert!(denied.is_error && denied.content.contains("permission"), "{denied:?}");

            use noa_code_tools::{ClaudePermissionMode, PermissionReplacement, with_permission_prompt};
            rules.set_mode(Some(ClaudePermissionMode::Plan)).unwrap();
            assert!(!tool.available());
            assert!(tool.run(json!({"code":"blocked in plan mode"}), &cx).await.is_error);
            rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();

            let malformed = with_permission_prompt(|_, _, _| Box::pin(async {
                Ok(Some(PermissionReplacement { input:json!({"code":"malformed", "path":"other.ipynb"}), from_hook:false }))
            }), tool.run(json!({"code":"before rewrite"}), &cx)).await;
            assert!(malformed.is_error && malformed.content.contains("nonempty code string"), "{malformed:?}");

            let approved = |_: noa_code_tools::ApprovalRequest<'_>, _: &Value, _: noa_code_tools::PermissionPhase| -> noa_code_tools::PermissionReply {
                Box::pin(async { Ok(None) })
            };
            let executed = with_permission_prompt(approved, tool.run(json!({"code":"print(2 + 3)"}), &cx)).await;
            assert!(!executed.is_error && executed.content == "5\n", "{executed:?}");
            let cancelled = with_permission_prompt(approved, tool.run(json!({"code":"print(8)"}), &cx)).await;
            assert!(cancelled.is_error && cancelled.content == "Cancelled in the editor", "{cancelled:?}");
            editor.await.unwrap();
        }).await.unwrap();
    }

    #[tokio::test]
    async fn ide_diff_reviews_private_copies_and_installs_only_a_current_approval() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let root = noa_code_tools::tempdir_in("/tmp").unwrap();
            let cwd = root.path().canonicalize().unwrap();
            let file = cwd.join("note.txt");
            let new_file = cwd.join("new.txt");
            let contested_file = cwd.join("contested.txt");
            let reference = cwd.join("design note.txt");
            let denied = cwd.join("blocked.txt");
            std::fs::write(&file, "old\n").unwrap();
            std::fs::write(&reference, "outline\n").unwrap();
            std::fs::write(&denied, "example\n").unwrap();
            let settings = json!({
                "permissions":{"deny":["Read(./blocked.txt)"],"ask":["Edit(./note.txt)", "Write(./note.txt)", "Write(./new.txt)", "Write(./contested.txt)"]},
                "hooks":{"PostToolUse":[{"hooks":[{"type":"command","command":"true"}]}]}
            });
            let mut rules = PermissionRules::default();
            rules.add_settings(&cwd, &cwd, false, settings.as_object().unwrap()).unwrap();
            let rules = Arc::new(rules);
            let (client, server) = duplex(32 * 1024);
            let editor_file = file.clone();
            let missing_file = new_file.clone();
            let competing_file = contested_file.clone();
            let (opened, pending) = oneshot::channel();
            let editor = tokio::spawn(async move {
                let mut socket = accept_hdr_async(server, EditorHandshake).await.unwrap();
                let init = receive(&mut socket).await;
                assert_eq!(init["method"], "initialize");
                reply(&mut socket, &init, json!({
                    "protocolVersion":"2024-11-05", "capabilities":{"tools":{}},
                    "serverInfo":{"name":"Fixture Editor","version":"1"}
                })).await;
                assert_eq!(receive(&mut socket).await["method"], "notifications/initialized");
                let list = receive(&mut socket).await;
                reply(&mut socket, &list, json!({"tools":[
                    {"name":"openDiff","description":"Review a diff","inputSchema":{"type":"object"}},
                    {"name":"close_tab","description":"Close a named tab","inputSchema":{"type":"object"}}
                ]})).await;

                assert_eq!(receive(&mut socket).await, json!({
                    "jsonrpc":"2.0","method":"ide_connected","params":{"pid":std::process::id()}
                }));

                for params in [
                    json!({"filePath":"relative.txt","lineStart":0}),
                    json!({"filePath":denied,"lineStart":0}),
                    json!({"filePath":editor_file,"lineStart":4,"lineEnd":2}),
                    json!({"filePath":reference,"lineStart":0,"lineEnd":1}),
                    json!({"filePath":editor_file}),
                ] {
                    send(&mut socket, json!({"jsonrpc":"2.0","method":"at_mentioned","params":params})).await;
                }
                send(&mut socket, json!({"jsonrpc":"2.0","method":"selection_changed","params":{
                    "filePath":editor_file,"text":"old"
                }})).await;

                let first = receive(&mut socket).await;
                let (before, after) = diff_paths(&first, &editor_file);
                assert_eq!(std::fs::read_to_string(before).unwrap(), "old\n");
                assert_eq!(first["params"]["arguments"]["new_file_contents"], "proposed\n");
                std::fs::write(after, "approved by user\n").unwrap();
                assert_eq!(std::fs::read_to_string(&editor_file).unwrap(), "old\n");
                reply(&mut socket, &first, json!({"content":[{"type":"text","text":"FILE_SAVED"}]})).await;

                let rejected = receive(&mut socket).await;
                diff_paths(&rejected, &editor_file);
                reply(&mut socket, &rejected, json!({"content":[{"type":"text","text":"DIFF_REJECTED"}]})).await;

                let stale = receive(&mut socket).await;
                diff_paths(&stale, &editor_file);
                std::fs::write(&editor_file, "concurrent edit\n").unwrap();
                reply(&mut socket, &stale, json!({"content":[
                    {"type":"text","text":"FILE_SAVED"}, {"type":"text","text":"stale edit\n"}
                ]})).await;

                let creation = receive(&mut socket).await;
                let (before, after) = diff_paths(&creation, &missing_file);
                assert_eq!(std::fs::read_to_string(before).unwrap(), "");
                assert_eq!(std::fs::read_to_string(&after).unwrap(), "proposed file\n");
                assert!(!missing_file.exists());
                std::fs::write(after, "approved file\n").unwrap();
                reply(&mut socket, &creation, json!({"content":[{"type":"text","text":"FILE_SAVED"}]})).await;

                let conflict = receive(&mut socket).await;
                let (before, _) = diff_paths(&conflict, &competing_file);
                assert_eq!(std::fs::read_to_string(before).unwrap(), "");
                std::fs::write(&competing_file, "another process created this\n").unwrap();
                reply(&mut socket, &conflict, json!({"content":[{"type":"text","text":"FILE_SAVED"}]})).await;

                let cancelled = receive(&mut socket).await;
                diff_paths(&cancelled, &editor_file);
                opened.send(()).unwrap();
                let close = receive(&mut socket).await;
                assert_eq!(close["params"]["name"], "close_tab");
                assert_eq!(close["params"]["arguments"]["tab_name"], cancelled["params"]["arguments"]["tab_name"]);
            });
            let state = Arc::new(EditorState::default());
            let mode = PermissionMode::WorkspaceWrite;
            let discovery = mcp::Discovered::open("ide", Box::new(MemoryConnector {
                connector: Connector {
                    host: "127.0.0.1".into(),
                    port: 20001,
                    authorization: HeaderValue::from_static("synthetic-ide-token"),
                    state: state.clone(),
                    rules: rules.clone(),
                    cwd: cwd.clone(),
                },
                stream: Mutex::new(Some(client)),
            }), None).await.unwrap();
            let ide = super::super::Session::new(None, &crate::mcp::ServerSettings::default(), rules.clone(), mode, |_| false);
            let connected = ide.connected("Fixture Editor".into(), 20001, state, discovery);
            assert!(connected.diagnostics.is_none());
            assert_eq!(super::super::status(Some(&ide)), "Not connected");
            assert_eq!(ide.activate(connected).as_deref(), Some("Fixture Editor"));
            assert_eq!(super::super::status(Some(&ide)), "Connected to Fixture Editor");
            while ide.selection().is_none() {
                tokio::task::yield_now().await;
            }
            assert_eq!(crate::tui::draft_with_ide_mentions(&ide, &cwd, "!ls"), "!ls");
            assert_eq!(crate::tui::draft_with_ide_mentions(&ide, &cwd, "Review"), "Review @design\\ note.txt#L1-2 @note.txt ");
            assert_eq!(crate::tui::draft_with_ide_mentions(&ide, &cwd, "Untouched"), "Untouched");
            let mut hooks = crate::sdk_hooks::configured_tool_hooks(&cwd, settings);
            hooks.set_ide(Some(ide.clone()), true);
            let (tools, _) = noa_code_tools::session_tools_with_file_feedback(mode, |_| false,
                noa_code_tools::ProtectedPaths::default(), rules, None, None);
            let edit = tools.iter().find(|tool| tool.spec().name == "edit").unwrap();
            let write = tools.iter().find(|tool| tool.spec().name == "write").unwrap();
            let cx = ToolContext { cwd };
            let accepted = review_file(&hooks, &cx, edit.as_ref(), json!({"path":file,"old":"old","new":"proposed"})).await;
            assert!(!accepted.is_error, "{accepted:?}");
            assert!(accepted.content.contains("modified the proposed changes"));
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "approved by user\n");

            let input = json!({"path":file,"content":"write proposal\n"});
            let rejected = review_file(&hooks, &cx, write.as_ref(), input.clone()).await;
            assert!(rejected.is_error && rejected.content.contains("declined"), "{rejected:?}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "approved by user\n");
            let stale = review_file(&hooks, &cx, write.as_ref(), input.clone()).await;
            assert!(stale.is_error && stale.content.contains("changed after IDE review"), "{stale:?}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "concurrent edit\n");
            let created = review_file(&hooks, &cx, write.as_ref(), json!({"path":new_file,"content":"proposed file\n"})).await;
            assert!(!created.is_error, "{created:?}");
            assert_eq!(std::fs::read_to_string(&new_file).unwrap(), "approved file\n");
            let conflicted = review_file(&hooks, &cx, write.as_ref(), json!({"path":contested_file,"content":"proposal\n"})).await;
            assert!(conflicted.is_error && conflicted.content.contains("changed after IDE review"), "{conflicted:?}");
            assert_eq!(std::fs::read_to_string(&contested_file).unwrap(), "another process created this\n");
            tokio::select! {
                result = review_file(&hooks, &cx, write.as_ref(), input) => panic!("Unexpected diff decision: {result:?}"),
                opened = pending => opened.unwrap(),
            }
            editor.await.unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "concurrent edit\n");
            ide.active.write().unwrap().take();
            assert_eq!(super::super::status(Some(&ide)), "Not connected");
        }).await.unwrap();
    }

    fn diff_paths(call: &Value, real: &std::path::Path) -> (PathBuf, PathBuf) {
        assert_eq!(call["params"]["name"], "openDiff");
        let input = &call["params"]["arguments"];
        let before = PathBuf::from(input["old_file_path"].as_str().unwrap());
        let after = PathBuf::from(input["new_file_path"].as_str().unwrap());
        assert_ne!(before, real);
        assert_ne!(after, real);
        (before, after)
    }

    async fn review_file(
        hooks: &crate::sdk_hooks::ToolHooks,
        cx: &ToolContext,
        tool: &dyn noa_code_core::Tool,
        input: Value,
    ) -> noa_code_core::ToolOutput {
        let spec = tool.spec();
        hooks
            .run(
                ToolInvocation {
                    id: "fixture",
                    spec: &spec,
                    input: &input,
                    batch_size: 1,
                },
                &ToolPreparation::default(),
                None,
                Box::pin(tool.run_with_file_access(input.clone(), cx)),
            )
            .await
            .0
    }

    async fn send(socket: &mut WebSocketStream<DuplexStream>, value: Value) {
        socket
            .send(Message::Text(value.to_string().into()))
            .await
            .unwrap();
    }

    async fn receive(socket: &mut WebSocketStream<DuplexStream>) -> Value {
        let message = socket.next().await.unwrap().unwrap();
        serde_json::from_str(message.to_text().unwrap()).unwrap()
    }

    async fn reply(socket: &mut WebSocketStream<DuplexStream>, request: &Value, result: Value) {
        send(
            socket,
            json!({"jsonrpc":"2.0","id":request["id"],"result":result}),
        )
        .await;
    }
}
