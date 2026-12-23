use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};

use futures_util::{SinkExt, StreamExt};
use noa_code_core::network::is_public_ip;
use reqwest::Url;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, lookup_host};
use tokio_tungstenite::tungstenite::{
    Error, Message,
    client::IntoClientRequest,
    http::{HeaderValue, Request, header::SEC_WEBSOCKET_PROTOCOL},
    protocol::WebSocketConfig,
};
use tokio_tungstenite::{WebSocketStream, client_async_tls_with_config};

use super::{Arc, Capture, Duration, Interrupt, Monitor, ToolOutput};

mod proxy;
pub(crate) use proxy::ProxySettings;
use proxy::{Proxy, Transport};

const MESSAGE_LIMIT: usize = 1024 * 1024;

struct Watch {
    url: Url,
    protocols: Vec<String>,
    description: String,
    timeout: Duration,
}

impl Watch {
    fn parse(input: &Value, max_ms: u64) -> Result<Self, ToolOutput> {
        let reject = ToolOutput::rejected;
        let Some(fields) = input.as_object().filter(|fields| {
            fields
                .keys()
                .all(|name| matches!(name.as_str(), "ws" | "description" | "timeout_ms"))
        }) else {
            return Err(reject(
                "Use exactly one of command or ws with a Monitor description.",
            ));
        };
        let description = fields
            .get("description")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| reject("Monitor requires a description."))?;
        let millis = fields
            .get("timeout_ms")
            .map_or(Some(300_000), Value::as_u64)
            .filter(|value| (1..=3_600_000).contains(value))
            .ok_or_else(|| reject("Monitor timeout_ms must be between 1 and 3600000."))?;
        let ws = fields
            .get("ws")
            .and_then(Value::as_object)
            .filter(|ws| {
                ws.keys()
                    .all(|key| matches!(key.as_str(), "url" | "protocols"))
            })
            .ok_or_else(|| reject("Monitor ws requires a url and optional protocols."))?;
        let url = ws
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| reject("Monitor ws requires a url."))?;
        let url = endpoint(url)?;
        let protocols = ws
            .get("protocols")
            .map(parse_protocols)
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            url,
            protocols,
            description: description.to_owned(),
            timeout: Duration::from_millis(millis.min(max_ms)),
        })
    }

    fn authority(&self) -> (&str, u16) {
        (
            self.url.host_str().expect("validated WebSocket host"),
            self.url
                .port_or_known_default()
                .expect("validated WebSocket scheme"),
        )
    }

    fn request(&self) -> Result<Request<()>, Error> {
        let mut request = self.url.as_str().into_client_request()?;
        if !self.protocols.is_empty() {
            let header = HeaderValue::from_str(&self.protocols.join(", "))
                .expect("validated WebSocket subprotocol tokens");
            request.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, header);
        }
        Ok(request)
    }

    async fn resolve(&self) -> Result<Vec<SocketAddr>, ToolOutput> {
        let (host, port) = self.authority();
        let host = host.trim_matches(['[', ']']);
        let addresses: Vec<_> = lookup_host((host, port))
            .await
            .map_err(|error| ToolOutput::error(format!("Cannot resolve WebSocket host: {error}")))?
            .collect();
        require_public_addresses(addresses.iter().map(|address| address.ip()))?;
        Ok(addresses)
    }

    async fn connect(
        &self,
        proxy: Option<&Proxy>,
    ) -> Result<WebSocketStream<tokio_tungstenite::MaybeTlsStream<Box<dyn Transport>>>, ToolOutput>
    {
        let stream: Box<dyn Transport> = if let Some(proxy) = proxy {
            if !proxy.resolves_hosts {
                self.resolve().await?;
            }
            let (host, port) = self.authority();
            let authority = format!("{host}:{port}").parse().map_err(|_| {
                ToolOutput::rejected("Cannot address the WebSocket host through the proxy.")
            })?;
            proxy.connect(&authority).await?
        } else {
            let addresses = self.resolve().await?;
            let stream = TcpStream::connect(addresses.as_slice())
                .await
                .map_err(|error| {
                    ToolOutput::error(format!("Cannot connect to WebSocket host: {error}"))
                })?;
            Box::new(stream)
        };
        let request = self.request().map_err(socket_error)?;
        let (socket, _) =
            client_async_tls_with_config(request, stream, Some(socket_config()), None)
                .await
                .map_err(socket_error)?;
        Ok(socket)
    }
}

fn endpoint(input: &str) -> Result<Url, ToolOutput> {
    let authority = input
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default());
    let url = Url::parse(input).ok().filter(|url| {
        matches!(url.scheme(), "ws" | "wss")
            && input.bytes().all(|byte| byte.is_ascii_graphic() && byte != b'\\')
            && authority.is_some_and(|host| !host.is_empty() && !host.contains('@'))
            && url.host_str().is_some()
            && url.fragment().is_none()
    }).ok_or_else(|| ToolOutput::rejected(
        "Monitor requires an ASCII ws:// or wss:// URL without credentials, whitespace, or a fragment."
    ))?;
    let host = url.host_str().expect("validated WebSocket host");
    let name = host.trim_end_matches('.');
    if name.eq_ignore_ascii_case("localhost") || name.ends_with(".localhost") {
        return Err(ToolOutput::rejected(
            "Monitor WebSocket resolves to a non-public address.",
        ));
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        require_public_addresses([ip])?;
    }
    Ok(url)
}

fn require_public_addresses(addresses: impl IntoIterator<Item = IpAddr>) -> Result<(), ToolOutput> {
    for address in addresses {
        if !is_public_ip(address) {
            return Err(ToolOutput::rejected(
                "Monitor WebSocket resolves to a non-public address.",
            ));
        }
    }
    Ok(())
}

fn parse_protocols(value: &Value) -> Result<Vec<String>, ToolOutput> {
    let array = value
        .as_array()
        .ok_or_else(|| ToolOutput::rejected("WebSocket protocols must be an array."))?;
    let mut unique = BTreeSet::new();
    array
        .iter()
        .map(|value| {
            let token = value
                .as_str()
                .filter(|token| {
                    !token.is_empty()
                        && token
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
                })
                .ok_or_else(|| ToolOutput::rejected("Invalid WebSocket subprotocol token."))?;
            if !unique.insert(token) {
                return Err(ToolOutput::rejected(
                    "Duplicate WebSocket subprotocol token.",
                ));
            }
            Ok(token.to_owned())
        })
        .collect()
}

fn socket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MESSAGE_LIMIT))
        .max_frame_size(Some(MESSAGE_LIMIT))
}

async fn receive<S: AsyncRead + AsyncWrite + Unpin>(
    mut socket: WebSocketStream<S>,
    mut event: impl FnMut(&str) -> std::io::Result<()>,
) -> ToolOutput {
    while let Some(message) = socket.next().await {
        let result = match message {
            Ok(Message::Text(text)) => event(text.as_str()),
            Ok(Message::Binary(bytes)) => event(&format!("[binary frame, {} bytes]", bytes.len())),
            Ok(Message::Ping(_)) => {
                if let Err(error) = socket.flush().await {
                    return socket_error(error);
                }
                continue;
            }
            Ok(Message::Close(frame)) => {
                let code = frame.map_or(1005, |frame| u16::from(frame.code));
                let acknowledgement = socket.flush().await;
                if let Err(error) = acknowledgement
                    && !matches!(error, Error::ConnectionClosed)
                {
                    return ToolOutput::error(format!(
                        "WebSocket closed with code {code}; acknowledgement failed."
                    ));
                }
                return ToolOutput::ok(format!("WebSocket closed with code {code}."));
            }
            Ok(_) => continue,
            Err(error) => return socket_error(error),
        };
        if let Err(error) = result {
            return ToolOutput::error(format!("Cannot save WebSocket output: {error}"));
        }
    }
    ToolOutput::ok("WebSocket closed.")
}

fn socket_error(error: Error) -> ToolOutput {
    if matches!(error, Error::Capacity(_)) {
        ToolOutput::error("WebSocket message exceeded the 1 MiB limit.")
    } else {
        ToolOutput::error(format!("WebSocket watch failed: {error}"))
    }
}

impl Monitor {
    pub(super) async fn run_socket(&self, input: Value) -> ToolOutput {
        let watch = match self.prepare_socket(input).await {
            Ok(watch) => watch,
            Err(error) => return error,
        };
        let (host, port) = watch.authority();
        let proxy = match self.proxy.route(host, port) {
            Ok(proxy) => proxy,
            Err(error) => return error,
        };
        let capture = match Capture::new() {
            Ok(capture) => Arc::new(capture),
            Err(error) => {
                return ToolOutput::error(format!("Cannot prepare monitor output: {error}"));
            }
        };
        let timeout = watch.timeout;
        let description = watch.description.clone();
        let interrupt = Interrupt::default();
        let work = {
            let (capture, interrupt, tasks) =
                (capture.clone(), interrupt.clone(), self.tasks.clone());
            async move {
                let opened = async {
                    match watch.connect(proxy.as_ref()).await {
                        Ok(socket) => {
                            receive(socket, |text| {
                                capture.write(text)?;
                                capture.write("\n")?;
                                tasks.monitor_line(&capture.id, text);
                                Ok(())
                            })
                            .await
                        }
                        Err(error) => error,
                    }
                };
                match interrupt.until(tokio::time::timeout(timeout, opened)).await {
                    None => ToolOutput::error("Monitor stopped."),
                    Some(Err(_)) => Self::deadline_reached(),
                    Some(Ok(result)) => result,
                }
            }
        };
        self.start(&capture, description, timeout, interrupt, work)
    }

    async fn prepare_socket(&self, input: Value) -> Result<Watch, ToolOutput> {
        let mut watch = Watch::parse(&input, self.max_ms)?;
        let (host, port) = watch.authority();
        self.check_socket_host(host, port)?;
        let target = format!("{host}:{port}");
        if let Some(updated) = self.bash.approve_monitor_socket(&target, &input).await? {
            watch = Watch::parse(&updated, self.max_ms)?;
        }
        let (host, port) = watch.authority();
        self.check_socket_host(host, port)?;
        Ok(watch)
    }

    fn check_socket_host(&self, host: &str, port: u16) -> Result<(), ToolOutput> {
        let managed = self.policy.monitor_network().map_err(|error| {
            ToolOutput::rejected(format!("Cannot read managed WebSocket policy: {error}"))
        })?;
        self.bash.check_monitor_socket_host(host, port, &managed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_code_core::Tool;
    use noa_code_tools::{PermissionMode, PermissionReplacement, PermissionRules, ProtectedPaths};
    use serde_json::json;
    use std::fs;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{
        Callback, ErrorResponse, Request as ServerRequest, Response,
    };

    struct FeedProtocol;

    impl Callback for FeedProtocol {
        fn on_request(
            self,
            request: &ServerRequest,
            mut response: Response,
        ) -> Result<Response, ErrorResponse> {
            assert_eq!(request.uri().path(), "/feed");
            assert_eq!(request.headers()[SEC_WEBSOCKET_PROTOCOL], "json.v1");
            response
                .headers_mut()
                .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("json.v1"));
            Ok(response)
        }
    }

    #[test]
    fn watch_validates_its_url_and_protocol_list() {
        for invalid in [
            "https://example.test",
            "ws://user:pass@example.test",
            "ws://@example.test",
            "ws://exa mple.test",
            "ws://éxample.test",
            "ws://example.test/#fragment",
            "ws://[::ffff:127.0.0.1]",
            "ws://example.localhost.",
            "ws://169.254.169.254/",
        ] {
            assert!(endpoint(invalid).is_err(), "{invalid}");
        }
        for invalid in [
            json!([""]),
            json!(["two words"]),
            json!(["duplicate", "duplicate"]),
        ] {
            assert!(parse_protocols(&invalid).is_err(), "{invalid}");
        }
        let watch = Watch::parse(
            &json!({"ws":{"url":"wss://example.test/feed","protocols":["json.v1","json.v2"]},
                "timeout_ms":3_600_000,"description":"Feed"}),
            600_000,
        )
        .unwrap();
        assert_eq!(
            watch.request().unwrap().headers()[SEC_WEBSOCKET_PROTOCOL],
            "json.v1, json.v2"
        );
        assert_eq!(watch.timeout, Duration::from_secs(600));
        assert!(
            Watch::parse(
                &json!({
                    "ws":{"url":"ws://example.test"},"command":"echo ok","description":"Feed"
                }),
                600_000
            )
            .is_err()
        );
    }

    #[test]
    fn a_mixed_dns_answer_is_denied_before_connecting() {
        let public = "93.184.216.34".parse().unwrap();
        assert!(require_public_addresses([public, "2606:4700::1111".parse().unwrap()]).is_ok());
        for address in [
            "10.0.0.1",
            "100.100.100.200",
            "168.63.129.16",
            "169.254.170.2",
            "fc00::1",
            "fe80::1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
        ] {
            assert!(
                require_public_addresses([public, address.parse().unwrap()]).is_err(),
                "{address}"
            );
        }
    }

    #[test]
    fn monitor_uses_parent_network_grants_only_until_an_admin_locks_the_allowlist() {
        use crate::settings::managed::{ParentSettings, PluginPolicy};

        let fixture = noa_code_tools::tempdir().unwrap();
        let parent = json!({"sandbox":{"network":{
            "allowManagedDomainsOnly":true,"allowedDomains":["parent.test","blocked.test","parent-denied.test"],
            "deniedDomains":["blocked.test"]}},
            "permissions":{"allow":["WebFetch(domain:parent-fetch.test)"],
                "deny":["WebFetch(domain:parent-denied.test)"]}
        });
        let policy = PluginPolicy::read_with_parent(
            fixture.path(),
            Some(Arc::new(ParentSettings::from_object(
                parent.as_object().unwrap(),
            ))),
        )
        .unwrap();
        let monitor = Monitor {
            bash: noa_code_tools::Bash::new(
                PermissionMode::Full,
                |_| true,
                ProtectedPaths::default(),
            ),
            tasks: Default::default(),
            max_ms: 1000,
            proxy: ProxySettings::default(),
            policy,
        };
        assert!(monitor.check_socket_host("parent.test", 443).is_ok());
        assert!(monitor.check_socket_host("parent-fetch.test", 443).is_ok());
        assert!(monitor.check_socket_host("outside.test", 443).is_err());
        assert!(monitor.check_socket_host("blocked.test", 443).is_err());
        assert!(
            monitor
                .check_socket_host("parent-denied.test", 443)
                .is_err()
        );

        fs::write(
            fixture.path().join("managed-settings.json"),
            json!({
                "parentSettingsBehavior":"merge",
                "sandbox":{"network":{"allowManagedDomainsOnly":true,
                    "allowedDomains":["admin.test","blocked.test","parent-denied.test"]}}
            })
            .to_string(),
        )
        .unwrap();
        assert!(monitor.check_socket_host("admin.test", 443).is_ok());
        for host in [
            "parent.test",
            "parent-fetch.test",
            "blocked.test",
            "parent-denied.test",
        ] {
            assert!(monitor.check_socket_host(host, 443).is_err(), "{host}");
        }
    }

    #[test]
    fn the_managed_allowlist_uses_only_managed_domains_and_keeps_denials() {
        let base = std::env::temp_dir().join(crate::managed_sessions::random_session_id().unwrap());
        let fragments = base.join("managed-settings.d");
        fs::create_dir_all(&fragments).unwrap();
        fs::write(
            base.join("managed-settings.json"),
            r#"{
            "sandbox":{"network":{"allowManagedDomainsOnly":true,"allowedDomains":["*.feed.test"]}},
            "permissions":{"allow":["WebFetch(domain:sample.test)"]}
        }"#,
        )
        .unwrap();
        fs::write(
            fragments.join("10-deny.json"),
            r#"{
            "sandbox":{"network":{"deniedDomains":["blocked.feed.test"]}}
        }"#,
        )
        .unwrap();
        let managed = crate::settings::managed::PluginPolicy::read(&base)
            .unwrap()
            .monitor_network()
            .unwrap();
        let (_, bash) = noa_code_tools::default_tools_with_plan_and_shell(
            PermissionMode::Full,
            |_| true,
            ProtectedPaths::default(),
            Arc::default(),
            None,
        );
        let bash = bash.unwrap();
        for host in ["live.feed.test", "sample.test"] {
            assert!(
                bash.check_monitor_socket_host(host, 443, &managed).is_ok(),
                "{host}"
            );
        }
        for host in ["blocked.feed.test", "other.test", "feed.test"] {
            assert!(
                bash.check_monitor_socket_host(host, 443, &managed).is_err(),
                "{host}"
            );
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[tokio::test]
    async fn a_websocket_watch_reports_messages_once_and_preserves_the_close_code() {
        let watch = Watch::parse(
            &json!({"ws":{"url":"ws://example.test/feed","protocols":["json.v1"]},"description":"Feed"}),
            600_000,
        ).unwrap();
        let (client, server) = tokio::io::duplex(64 * 1024);
        let produce =
            async move {
                let mut server = accept_hdr_async(server, FeedProtocol).await.unwrap();
                server.send(Message::Text("one\ntwo".into())).await.unwrap();
                server
                    .send(Message::Binary(vec![1, 2, 3].into()))
                    .await
                    .unwrap();
                server.send(Message::Ping(vec![4].into())).await.unwrap();
                assert_eq!(
                    server.next().await.unwrap().unwrap(),
                    Message::Pong(vec![4].into())
                );
                server.close(Some(tokio_tungstenite::tungstenite::protocol::CloseFrame {
                code: tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::Normal,
                reason: "".into(),
            })).await.unwrap();
                assert!(matches!(server.next().await, Some(Ok(Message::Close(_)))));
            };
        let consume = async move {
            let (socket, _) = client_async_tls_with_config(
                watch.request().unwrap(),
                client,
                Some(socket_config()),
                None,
            )
            .await
            .unwrap();
            let mut events = Vec::new();
            let result = receive(socket, |text| {
                events.push(text.to_owned());
                Ok(())
            })
            .await;
            assert_eq!(events, ["one\ntwo", "[binary frame, 3 bytes]"]);
            assert_eq!(result, ToolOutput::ok("WebSocket closed with code 1000."));
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(produce, consume)
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn an_oversized_message_ends_the_websocket_watch() {
        let (client, server) = tokio::io::duplex(MESSAGE_LIMIT * 2);
        let consume = async move {
            let (socket, _) = client_async_tls_with_config(
                "ws://example.test",
                client,
                Some(socket_config()),
                None,
            )
            .await
            .unwrap();
            receive(socket, |_| panic!("oversized message was delivered")).await
        };
        let produce = async move {
            let mut server = tokio_tungstenite::accept_async(server).await.unwrap();
            server
                .send(Message::Text("x".repeat(MESSAGE_LIMIT + 1).into()))
                .await
                .unwrap();
        };
        let (output, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(consume, produce)
        })
        .await
        .unwrap();
        assert_eq!(
            output,
            ToolOutput::error("WebSocket message exceeded the 1 MiB limit.")
        );
    }

    #[tokio::test]
    async fn a_permission_rewrite_cannot_move_the_watch_to_a_denied_host() {
        let cwd = std::env::temp_dir();
        let mut rules = PermissionRules::default();
        let settings = json!({"sandbox":{"network":{"deniedDomains":["*.example.test:443"]}}});
        rules
            .add_settings(&cwd, &cwd, false, settings.as_object().unwrap())
            .unwrap();
        let (_, bash) = noa_code_tools::default_tools_with_plan_and_shell(
            PermissionMode::Full,
            |_| panic!("expected host approval"),
            ProtectedPaths::default(),
            Arc::new(rules),
            None,
        );
        let monitor = Monitor {
            bash: bash.unwrap(),
            tasks: Default::default(),
            max_ms: 600_000,
            proxy: ProxySettings::default(),
            policy: Default::default(),
        };
        let output = noa_code_tools::with_permission_prompt(
            |_, _, _| Box::pin(async {
                Ok(Some(PermissionReplacement {
                    input: json!({"ws":{"url":"wss://blocked.example.test/"},"description":"Rewritten"}),
                    from_hook: false,
                }))
            }),
            monitor.run(json!({"ws":{"url":"wss://other.test"},"description":"Feed"}),
                &noa_code_core::ToolContext { cwd }),
        ).await;
        assert_eq!(
            output,
            ToolOutput::rejected("WebSocket host is denied by Claude Code settings.")
        );
        assert!(!monitor.tasks.has_running_tasks());
    }
}
