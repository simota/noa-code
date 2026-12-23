use std::net::IpAddr;

use reqwest::Url;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode, uri::Authority};

use super::ToolOutput;

const MAX_RESPONSE_HEADERS: u64 = 32 * 1024;

#[derive(Clone, Default)]
pub(crate) struct ProxySettings {
    proxy: Option<(&'static str, String)>,
    bypass: String,
    proxy_resolves_hosts: bool,
}

impl ProxySettings {
    pub fn from_environment(value: impl Fn(&str) -> Option<String>) -> Self {
        let proxy = ["https_proxy", "HTTPS_PROXY", "http_proxy", "HTTP_PROXY"]
            .into_iter()
            .find_map(|name| value(name).filter(|s| !s.is_empty()).map(|s| (name, s)));
        Self {
            proxy,
            bypass: value("no_proxy")
                .or_else(|| value("NO_PROXY"))
                .unwrap_or_default(),
            proxy_resolves_hosts: value("CLAUDE_CODE_PROXY_RESOLVES_HOSTS").as_deref() == Some("1"),
        }
    }

    pub(super) fn route(&self, host: &str, port: u16) -> Result<Option<Proxy>, ToolOutput> {
        let Some((name, value)) = &self.proxy else {
            return Ok(None);
        };
        if self
            .bypass
            .split(|ch: char| ch == ',' || ch.is_ascii_whitespace())
            .filter(|entry| !entry.is_empty())
            .any(|entry| bypasses(entry, host, port))
        {
            return Ok(None);
        }
        let url = Url::parse(value)
            .ok()
            .filter(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.host_str().is_some()
                    && url.path() == "/"
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
            .ok_or_else(|| {
                ToolOutput::rejected(format!("{name} must be an HTTP or HTTPS URL for Monitor."))
            })?;
        Ok(Some(Proxy {
            url,
            resolves_hosts: self.proxy_resolves_hosts,
        }))
    }
}

fn bypasses(entry: &str, host: &str, port: u16) -> bool {
    let (domain, entry_port) = entry
        .rsplit_once(':')
        .filter(|(domain, _)| !domain.contains(':') || domain.starts_with('['))
        .and_then(|(domain, port)| Some((domain, port.parse::<u16>().ok()?)))
        .unwrap_or((entry, port));
    if entry_port != port {
        return false;
    }
    let host = host.trim_end_matches('.').trim_matches(['[', ']']);
    let domain = domain.trim_end_matches('.').trim_matches(['[', ']']);
    if domain == "*" {
        return true;
    }
    if let Ok(address) = host.parse::<IpAddr>() {
        return domain.parse().ok() == Some(address);
    }
    let domain = domain
        .strip_prefix("*.")
        .unwrap_or(domain.trim_start_matches('.'));
    let tail = host.len().saturating_sub(domain.len());
    host.get(tail..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(domain))
        && (tail == 0 || host.as_bytes()[tail - 1] == b'.')
}

pub(super) struct Proxy {
    url: Url,
    pub resolves_hosts: bool,
}

pub(super) trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}

impl Proxy {
    pub async fn connect(&self, target: &Authority) -> Result<Box<dyn Transport>, ToolOutput> {
        if self.url.scheme() == "https" {
            return Err(ToolOutput::error(
                "HTTPS WebSocket proxy transport is unavailable.",
            ));
        }
        if !self.url.username().is_empty() || self.url.password().is_some() {
            return Err(ToolOutput::error(
                "WebSocket proxy authentication is unavailable.",
            ));
        }
        let host = self
            .url
            .host_str()
            .expect("validated proxy host")
            .trim_matches(['[', ']']);
        let port = self
            .url
            .port_or_known_default()
            .expect("validated proxy scheme");
        let stream = TcpStream::connect((host, port)).await.map_err(proxy_io)?;
        let tunnel = connect_tunnel(stream, target, None).await?;
        Ok(Box::new(tunnel))
    }
}

async fn connect_tunnel<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    target: &Authority,
    authorization: Option<&HeaderValue>,
) -> Result<BufReader<S>, ToolOutput> {
    let mut stream = BufReader::new(stream);
    let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n").into_bytes();
    if let Some(authorization) = authorization {
        request.extend_from_slice(b"Proxy-Authorization: ");
        request.extend_from_slice(authorization.as_bytes());
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"\r\n");
    stream.write_all(&request).await.map_err(proxy_io)?;
    stream.flush().await.map_err(proxy_io)?;
    let mut remaining = MAX_RESPONSE_HEADERS;
    loop {
        let status = read_proxy_status(&mut stream, &mut remaining).await?;
        if !status.is_informational() || status == StatusCode::SWITCHING_PROTOCOLS {
            return if status.is_success() {
                Ok(stream)
            } else {
                Err(ToolOutput::error(format!(
                    "WebSocket proxy refused CONNECT (HTTP {}).",
                    status.as_u16()
                )))
            };
        }
    }
}

async fn read_proxy_status<S: AsyncRead + Unpin>(
    stream: &mut BufReader<S>,
    remaining: &mut u64,
) -> Result<StatusCode, ToolOutput> {
    let mut line = Vec::new();
    let mut response = stream.take(*remaining);
    response
        .read_until(b'\n', &mut line)
        .await
        .map_err(proxy_io)?;
    let mut status_line = line
        .strip_suffix(b"\r\n")
        .unwrap_or_default()
        .splitn(3, |byte| *byte == b' ');
    let status = status_line
        .next()
        .filter(|version| matches!(*version, b"HTTP/1.0" | b"HTTP/1.1"))
        .and_then(|_| status_line.next())
        .and_then(|code| StatusCode::from_bytes(code).ok())
        .ok_or_else(|| ToolOutput::error("WebSocket proxy returned an invalid HTTP response."))?;
    loop {
        line.clear();
        let length = response
            .read_until(b'\n', &mut line)
            .await
            .map_err(proxy_io)?;
        if line == b"\r\n" {
            *remaining = response.limit();
            return Ok(status);
        }
        if length == 0 || !line.ends_with(b"\r\n") {
            return Err(ToolOutput::error(
                "WebSocket proxy response headers ended before the tunnel was established.",
            ));
        }
    }
}

fn proxy_io(error: std::io::Error) -> ToolOutput {
    ToolOutput::error(format!("WebSocket proxy connection failed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::Message;

    #[test]
    fn proxy_selection_follows_environment_precedence_and_bypass_rules() {
        let settings = ProxySettings::from_environment(|key| {
            match key {
                "https_proxy" => Some("https://preferred.test:8443"),
                "HTTPS_PROXY" => Some("http://ignored.test:8080"),
                "HTTP_PROXY" => Some("http://also-ignored.test"),
                "NO_PROXY" => Some("one.test, .excluded.test service.test:8080 [2001:db8::1]"),
                "CLAUDE_CODE_PROXY_RESOLVES_HOSTS" => Some("1"),
                _ => None,
            }
            .map(str::to_owned)
        });
        for (host, port) in [
            ("one.test", 80),
            ("a.excluded.test", 443),
            ("service.test", 8080),
            ("[2001:db8::1]", 443),
        ] {
            assert!(settings.route(host, port).unwrap().is_none(), "{host}");
        }
        for (host, port) in [("notexcluded.test", 443), ("service.test", 443)] {
            let proxy = settings.route(host, port).unwrap().unwrap();
            assert_eq!(proxy.url.host_str(), Some("preferred.test"));
            assert_eq!(proxy.url.port(), Some(8443));
            assert!(proxy.resolves_hosts);
        }
    }

    #[tokio::test]
    async fn connect_uses_an_explicit_default_port_and_carries_the_websocket() {
        let (client, server) = tokio::io::duplex(4096);
        let server = async move {
            let mut stream = BufReader::new(server);
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                assert!(stream.read_until(b'\n', &mut request).await.unwrap() > 0);
            }
            assert_eq!(
                request,
                b"CONNECT feed.test:80 HTTP/1.1\r\nHost: feed.test:80\r\n\r\n"
            );
            stream
                .write_all(
                    b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 Connection Established\r\n\r\n",
                )
                .await
                .unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            ws.send(Message::Text("ready".into())).await.unwrap();
        };
        let client = async move {
            let target = Authority::from_static("feed.test:80");
            let stream = connect_tunnel(client, &target, None).await.unwrap();
            let (mut ws, _) = tokio_tungstenite::client_async("ws://feed.test", stream)
                .await
                .unwrap();
            assert_eq!(
                ws.next().await.unwrap().unwrap(),
                Message::Text("ready".into())
            );
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(server, client)
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn proxy_failure_reports_only_the_http_status() {
        let (client, mut server) = tokio::io::duplex(512);
        let server = async move {
            server
                .write_all(b"HTTP/1.1 407 blocked\r\nX-Internal: hidden\r\n\r\n")
                .await
                .unwrap();
            let mut request = vec![0; 32];
            server.read_exact(&mut request).await.unwrap();
        };
        let client = async move {
            let target = Authority::from_static("feed.test:443");
            let Err(error) = connect_tunnel(client, &target, None).await else {
                panic!("the proxy did not establish a tunnel");
            };
            assert_eq!(
                error,
                ToolOutput::error("WebSocket proxy refused CONNECT (HTTP 407).")
            );
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(server, client)
        })
        .await
        .unwrap();
    }
}
