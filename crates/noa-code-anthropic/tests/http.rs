use noa_code_anthropic::{
    AnthropicClient, AwsAuthConfig, AwsCredentialProvider, CloudGateway, CloudGatewayProtocol,
    RateLimitTracker, RateLimitWindow, RateLimits, SpendLimitDetails, TimeoutSettings,
};
use noa_code_core::{Block, Message, ModelClient, ModelError, Request, Role, StopReason};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SSE_BODY: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{}}\n\n\
event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n\
event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n\
event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

async fn serve(responses: Vec<String>) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let mut requests = Vec::new();
        for response in responses {
            let (mut socket, _) = listener.accept().await.unwrap();
            requests.push(read_request(&mut socket).await);
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        }
        requests
    });
    (format!("http://{addr}"), handle)
}

async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = socket.read(&mut chunk).await.unwrap();
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf).to_string();
        if let Some(head_end) = text.find("\r\n\r\n") {
            let length: usize = text[..head_end]
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse().unwrap())
                })
                .unwrap_or(0);
            if buf.len() >= head_end + 4 + length {
                return text;
            }
        }
    }
}

fn http(status: &str, extra: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn hello() -> [Message; 1] {
    [Message {
        role: Role::User,
        blocks: vec![Block::Text("hi".into())],
    }]
}

#[tokio::test]
async fn records_usage_windows_on_generation_responses_and_spend_refusals() {
    let limits = RateLimitTracker::default();
    let five_hour = "anthropic-ratelimit-unified-5h-utilization: 0.125\r\n\
        anthropic-ratelimit-unified-5h-reset: 1772413200\r\n";
    let refused = "anthropic-ratelimit-unified-overage-utilization: 1.02\r\n\
        anthropic-ratelimit-unified-overage-reset: 1773018000\r\n\
        anthropic-ratelimit-unified-overage-disabled-reason: org_spend_cap_reached\r\n";
    let (base, server) = serve(vec![
        http("200 OK", five_hour, r#"{"input_tokens":19}"#),
        http("200 OK", five_hour, SSE_BODY),
        http(
            "429 Too Many Requests",
            refused,
            r#"{"error":{"type":"billing_error","message":"spend limit reached"}}"#,
        ),
        http("200 OK", "", SSE_BODY),
    ])
    .await;
    let client =
        AnthropicClient::new("test-key".into(), base).with_rate_limits(Some(limits.clone()));
    let messages = hello();
    let request = Request {
        system: "fixture",
        tools: &[],
        messages: &messages,
    };
    assert_eq!(client.count_input_tokens(&request).await.unwrap(), Some(19));
    assert_eq!(limits.snapshot(), RateLimits::default());
    client.send(&request, &mut |_| {}).await.unwrap();
    assert_eq!(
        limits.snapshot().five_hour,
        Some(RateLimitWindow {
            used_percentage: 12.5,
            resets_at: 1772413200
        })
    );
    assert!(matches!(
        client.send(&request, &mut |_| {}).await,
        Err(ModelError::Http { status: 429, .. })
    ));
    assert_eq!(
        limits.snapshot().spend_limit,
        Some(RateLimitWindow {
            used_percentage: 102.0,
            resets_at: 1773018000
        })
    );
    client.send(&request, &mut |_| {}).await.unwrap();
    assert_eq!(limits.snapshot(), RateLimits::default());
    assert_eq!(server.await.unwrap().len(), 4);
}

#[tokio::test]
async fn reads_spend_amounts_from_the_authenticated_gateway_usage_endpoint() {
    let limits = RateLimitTracker::default();
    let spend_headers = "anthropic-ratelimit-unified-overage-utilization: 0.54\r\n\
        anthropic-ratelimit-unified-overage-reset: 1790812800\r\n\
        anthropic-ratelimit-unified-representative-claim: overage\r\n";
    let (base, server) = serve(vec![
        http("200 OK", spend_headers, SSE_BODY),
        http("200 OK", "", r#"{
            "extra_usage": {"is_enabled":true,"currency":"USD","used_credits":27140,"monthly_limit":50000},
            "limits": [{"kind":"spend","group":"monthly","resets_at":"2026-10-01T00:00:00.000Z","is_active":true}]
        }"#),
    ]).await;
    let client = AnthropicClient::new(String::new(), format!("{base}/proxy"))
        .with_auth_token("fixture-bearer".into())
        .with_rate_limits(Some(limits.clone()));
    let messages = hello();
    let request = Request {
        system: "fixture",
        tools: &[],
        messages: &messages,
    };
    client.send(&request, &mut |_| {}).await.unwrap();
    let (requests, amounts) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let requests = server.await.unwrap();
        let amounts = loop {
            if let Some(amounts) = limits.snapshot().spend_details {
                break amounts;
            }
            tokio::task::yield_now().await;
        };
        (requests, amounts)
    })
    .await
    .unwrap();
    assert!(requests[0].starts_with("POST /proxy/v1/messages HTTP/1.1"));
    assert!(requests[1].starts_with("GET /proxy/api/oauth/usage HTTP/1.1"));
    assert!(
        requests[1]
            .lines()
            .any(|line| line == "authorization: Bearer fixture-bearer")
    );
    assert_eq!(
        amounts,
        SpendLimitDetails {
            used_usd: 271.4,
            limit_usd: 500.0,
            period: "monthly"
        }
    );
}

#[tokio::test]
async fn count_input_tokens_reads_the_json_response() {
    let (base, server) = serve(vec![
        http("200 OK", "", r#"{"input_tokens":419}"#),
        http("200 OK", "", r#"{"input_tokens":"invalid"}"#),
    ])
    .await;
    let client = AnthropicClient::new("test-key".into(), base);
    let messages = hello();
    let request = Request {
        system: "fixture",
        tools: &[],
        messages: &messages,
    };
    assert_eq!(
        client.count_input_tokens(&request).await.unwrap(),
        Some(419)
    );
    assert!(matches!(
        client.count_input_tokens(&request).await,
        Err(ModelError::Protocol(_))
    ));
    assert!(
        server
            .await
            .unwrap()
            .iter()
            .all(|request| request.starts_with("POST /v1/messages/count_tokens HTTP/1.1\r\n"))
    );
}

#[tokio::test]
async fn streams_text_and_sends_required_headers() {
    let (base, server) = serve(vec![http("200 OK", "", SSE_BODY)]).await;
    let client = AnthropicClient::new("test-key".into(), base);
    let messages = hello();
    let mut shown = String::new();
    let response = client
        .send(
            &Request {
                system: "s",
                tools: &[],
                messages: &messages,
            },
            &mut |t| shown.push_str(t),
        )
        .await
        .unwrap();
    assert_eq!(shown, "hello");
    assert_eq!(response.stop, StopReason::EndTurn);
    let request = server.await.unwrap().remove(0).to_ascii_lowercase();
    assert!(request.starts_with("post /v1/messages "));
    assert!(request.contains("x-api-key: test-key"));
    assert!(request.contains("anthropic-version: 2026-10-21"));
    assert!(request.contains("anthropic-beta: server-side-fallback-2026-07-01"));
    let (_, body) = request.split_once("\r\n\r\n").unwrap();
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    assert!(body.get("fallbacks").is_none());
}

#[tokio::test]
async fn a_gzip_encoded_stream_is_requested_and_decoded_unless_compression_is_disabled() {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut encoder, SSE_BODY.as_bytes()).unwrap();
    let compressed = encoder.finish().unwrap();
    for (pairs, accepted) in [
        (&[][..], "gzip"),
        (
            &[("CLAUDE_CODE_DISABLE_RESPONSE_COMPRESSION", "1")][..],
            "identity",
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let body = compressed.clone();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await.to_ascii_lowercase();
            let encoded = request.contains("accept-encoding: gzip");
            let (encoding, body) = if encoded {
                ("content-encoding: gzip\r\n", body)
            } else {
                ("", SSE_BODY.as_bytes().to_vec())
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n{encoding}content-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(&body).await.unwrap();
            socket.shutdown().await.unwrap();
            request
        });
        let client = AnthropicClient::new("test-key".into(), base).with_network(network(pairs));
        let messages = hello();
        let mut shown = String::new();
        client
            .send(
                &Request {
                    system: "s",
                    tools: &[],
                    messages: &messages,
                },
                &mut |t| shown.push_str(t),
            )
            .await
            .unwrap();
        assert_eq!(shown, "hello");
        let request = server.await.unwrap();
        assert!(
            request.contains(&format!("accept-encoding: {accepted}")),
            "{request}"
        );
    }
}

#[tokio::test]
async fn overloaded_status_is_transient_with_retry_after_and_bad_request_is_not() {
    let (base, server) = serve(vec![http("529 Overloaded", "retry-after: 3\r\n", "{}")]).await;
    let client = AnthropicClient::new("k".into(), base);
    let messages = hello();
    let request = Request {
        system: "s",
        tools: &[],
        messages: &messages,
    };
    let error = client.send(&request, &mut |_| {}).await.unwrap_err();
    assert!(matches!(error, ModelError::Http { status: 529, .. }));
    assert!(error.is_transient());
    assert_eq!(error.retry_after(), Some(std::time::Duration::from_secs(3)));
    assert_eq!(server.await.unwrap().len(), 1);

    let (base, _server) = serve(vec![http("400 Bad Request", "", "{\"error\":\"bad\"}")]).await;
    let client = AnthropicClient::new("k".into(), base);
    let error = client.send(&request, &mut |_| {}).await.unwrap_err();
    assert!(
        matches!(error, ModelError::Http { status: 400, ref body, .. } if body.contains("bad"))
    );
    assert!(!error.is_transient());
}

#[tokio::test]
async fn connection_closed_mid_stream_is_a_transient_transport_error() {
    let cut = &SSE_BODY[..SSE_BODY.find("event: message_delta").unwrap()];
    let (base, _server) = serve(vec![format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{cut}"
    )])
    .await;
    let client = AnthropicClient::new("k".into(), base);
    let messages = hello();
    let mut shown = String::new();
    let error = client
        .send(
            &Request {
                system: "s",
                tools: &[],
                messages: &messages,
            },
            &mut |t| shown.push_str(t),
        )
        .await
        .unwrap_err();
    assert_eq!(shown, "hello");
    assert!(matches!(error, ModelError::Transport(_)), "{error}");
    assert!(error.is_transient());
}

#[tokio::test]
async fn message_stop_completes_the_response_even_if_http_closes_early() {
    let declared_length = SSE_BODY.len() + 1024;
    let (base, server) = serve(vec![format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {declared_length}\r\nconnection: close\r\n\r\n{SSE_BODY}"
    )])
    .await;
    let client = AnthropicClient::new("test-key".into(), base);
    let messages = hello();
    let mut shown = String::new();
    let response = client
        .send(
            &Request {
                system: "s",
                tools: &[],
                messages: &messages,
            },
            &mut |text| shown.push_str(text),
        )
        .await
        .unwrap();
    assert_eq!(response.stop, StopReason::EndTurn);
    assert_eq!(response.blocks, [Block::Text("hello".into())]);
    assert_eq!(shown, "hello");
    assert_eq!(server.await.unwrap().len(), 1);
}

#[tokio::test]
async fn stream_errors_do_not_expose_the_api_key_in_diagnostics() {
    let key = "synthetic-key-for-redaction-test";
    let body = format!(
        "data: {{\"type\":\"error\",\"error\":{{\"type\":\"overloaded_error\",\"message\":\"request key {key}\"}}}}\n\n"
    );
    let (base, server) = serve(vec![http("200 OK", "", &body)]).await;
    let client = AnthropicClient::new(key.into(), base);
    let error = client
        .send(
            &Request {
                system: "s",
                tools: &[],
                messages: &hello(),
            },
            &mut |_| {},
        )
        .await
        .unwrap_err();
    assert!(error.is_transient());
    let diagnostic = error.to_string();
    assert!(diagnostic.contains("request key [redacted]"));
    assert!(!diagnostic.contains(key));
    assert_eq!(server.await.unwrap().len(), 1);
}

async fn serve_slowly(pause: std::time::Duration, events: usize) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let body = SSE_BODY.split_inclusive("\n\n").collect::<Vec<_>>();
        for (index, event) in body.iter().enumerate() {
            if index < events {
                socket.write_all(event.as_bytes()).await.unwrap();
                socket.flush().await.unwrap();
                tokio::time::sleep(pause).await;
            }
        }
        if events < body.len() {
            tokio::time::sleep(pause * 4).await;
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn a_slow_stream_finishes_while_data_keeps_arriving_and_a_stall_is_transient() {
    let messages = hello();
    let request = Request {
        system: "s",
        tools: &[],
        messages: &messages,
    };
    let pause = std::time::Duration::from_millis(300);
    let mut client = AnthropicClient::new("k".into(), serve_slowly(pause, 5).await);
    client.timeouts = TimeoutSettings::uniform(std::time::Duration::from_millis(900));
    let started = std::time::Instant::now();
    let response = client.send(&request, &mut |_| {}).await.unwrap();
    assert_eq!(response.stop, StopReason::EndTurn);
    assert!(started.elapsed() > std::time::Duration::from_millis(900));

    let mut client = AnthropicClient::new("k".into(), serve_slowly(pause, 3).await).with_network(
        network(&[("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1")]),
    );
    client.timeouts = TimeoutSettings::uniform(std::time::Duration::from_millis(900));
    let error = client.send(&request, &mut |_| {}).await.unwrap_err();
    assert!(
        matches!(error, ModelError::Transport(ref detail) if detail.contains("no data")),
        "{error}"
    );
    assert!(error.is_transient());
}

#[tokio::test]
async fn a_base_url_with_a_trailing_slash_reaches_the_messages_endpoint() {
    let (base, server) = serve(vec![http("200 OK", "", SSE_BODY)]).await;
    let client = AnthropicClient::new("k".into(), format!("{base}/"));
    let messages = hello();
    client
        .send(
            &Request {
                system: "s",
                tools: &[],
                messages: &messages,
            },
            &mut |_| {},
        )
        .await
        .unwrap();
    let request = server.await.unwrap().remove(0).to_ascii_lowercase();
    assert!(request.starts_with("post /v1/messages "), "{request}");
}

#[tokio::test]
async fn a_stalled_error_body_is_a_transient_failure_instead_of_a_hang() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        socket
            .write_all(b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 100\r\n\r\n{\"err")
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    });
    let mut client = AnthropicClient::new("k".into(), format!("http://{addr}"));
    client.timeouts = TimeoutSettings::uniform(std::time::Duration::from_millis(300));
    let messages = hello();
    let request = Request {
        system: "s",
        tools: &[],
        messages: &messages,
    };
    let error = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.send(&request, &mut |_| {}),
    )
    .await
    .expect("send must not hang on a stalled error body")
    .unwrap_err();
    assert!(error.is_transient(), "{error}");
}

struct RotatingHeaders(std::sync::Mutex<Vec<Vec<(String, String)>>>);

impl noa_code_anthropic::HeaderSource for RotatingHeaders {
    fn headers(&self, _rejected: bool) -> noa_code_anthropic::HeaderFuture<'_> {
        let next = self.0.lock().unwrap().remove(0);
        Box::pin(async move { next })
    }
}

#[tokio::test]
async fn generated_headers_are_sent_and_resent_once_after_a_rejection() {
    let token = |value: &str| vec![("X-Workspace-Token".to_owned(), value.to_owned())];
    let (base, server) = serve(vec![
        http(
            "401 Unauthorized",
            "",
            r#"{"error":{"type":"authentication_error"}}"#,
        ),
        http("200 OK", "", SSE_BODY),
    ])
    .await;
    let source = RotatingHeaders(std::sync::Mutex::new(vec![token("first"), token("second")]));
    let client = AnthropicClient::new("k".into(), base)
        .with_header_source(Some(std::sync::Arc::new(source)));
    let messages = hello();
    client
        .send(
            &Request {
                system: "s",
                tools: &[],
                messages: &messages,
            },
            &mut |_| {},
        )
        .await
        .unwrap();
    let requests: Vec<_> = server
        .await
        .unwrap()
        .into_iter()
        .map(|request| request.to_ascii_lowercase())
        .collect();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0].contains("x-workspace-token: first"),
        "{}",
        requests[0]
    );
    assert!(
        requests[1].contains("x-workspace-token: second"),
        "{}",
        requests[1]
    );
}

const MESSAGE_JSON: &str = r#"{"type":"message","content":[{"type":"text","text":"whole"}],"stop_reason":"end_turn","usage":{"input_tokens":3,"output_tokens":1}}"#;

fn cut_stream() -> String {
    let partial = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{}}\n\n";
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{partial}",
        partial.len()
    )
}

fn network(pairs: &'static [(&'static str, &'static str)]) -> noa_code_anthropic::NetworkOptions {
    noa_code_anthropic::NetworkOptions::from_lookup(|name| {
        pairs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    })
}

#[tokio::test]
async fn a_stream_that_fails_midway_falls_back_to_a_non_streaming_request() {
    let json = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{MESSAGE_JSON}",
        MESSAGE_JSON.len()
    );
    let (base, server) = serve(vec![cut_stream(), json]).await;
    let client = AnthropicClient::new("k".into(), base);
    let messages = hello();
    let request = Request {
        system: "s",
        tools: &[],
        messages: &messages,
    };
    let response = client.send(&request, &mut |_| {}).await.unwrap();
    assert_eq!(response.blocks, [Block::Text("whole".into())]);
    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].contains(r#""stream":true"#), "{}", requests[0]);
    assert!(requests[1].contains(r#""stream":false"#), "{}", requests[1]);

    let (base, server) = serve(vec![cut_stream()]).await;
    let client = AnthropicClient::new("k".into(), base).with_network(network(&[(
        "CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK",
        "1",
    )]));
    let error = client.send(&request, &mut |_| {}).await.unwrap_err();
    assert!(error.is_transient(), "{error}");
    assert_eq!(server.await.unwrap().len(), 1);
}

#[tokio::test]
async fn timed_out_non_streaming_fallbacks_are_resent_up_to_the_limit() {
    for (retries, requests) in [("0", 2), ("1", 3)] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = seen.clone();
        tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_request(&mut socket).await;
                if counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    socket.write_all(cut_stream().as_bytes()).await.unwrap();
                } else {
                    held.push(socket);
                }
            }
        });
        let pairs: &'static [(&'static str, &'static str)] = match retries {
            "0" => &[("CLAUDE_CODE_NONSTREAMING_TIMEOUT_RETRIES", "0")],
            _ => &[("CLAUDE_CODE_NONSTREAMING_TIMEOUT_RETRIES", "1")],
        };
        let mut client =
            AnthropicClient::new("k".into(), format!("http://{addr}")).with_network(network(pairs));
        client.timeouts = TimeoutSettings::uniform(std::time::Duration::from_millis(300));
        let messages = hello();
        let error = client
            .send(
                &Request {
                    system: "s",
                    tools: &[],
                    messages: &messages,
                },
                &mut |_| {},
            )
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("no complete response"),
            "{error}"
        );
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), requests);
    }
}

struct AwsHome(std::path::PathBuf);

impl AwsHome {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("noa-code-aws-http-{name}-{}", std::process::id()));
        std::fs::create_dir_all(path.join(".aws")).unwrap();
        Self(path)
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn runs(&self, name: &str) -> usize {
        std::fs::read_to_string(self.0.join(name))
            .unwrap_or_default()
            .len()
    }

    fn provider(
        &self,
        environment: &[(&str, &str)],
        refresh: Option<&str>,
    ) -> AwsCredentialProvider {
        let mut map: std::collections::BTreeMap<String, String> = environment
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        map.insert("HOME".into(), self.0.display().to_string());
        AwsCredentialProvider::new(
            AwsAuthConfig {
                environment: map,
                cwd: self.0.clone(),
                region: "us-west-2".into(),
                credential_export: None,
                auth_refresh: refresh.map(str::to_owned),
            },
            std::sync::Arc::new(std::process::Stdio::null),
        )
    }
}

impl Drop for AwsHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn json(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
async fn bedrock_requests_are_signed_with_chain_credentials_and_resolved_again_after_a_rejection() {
    let home = AwsHome::new("bedrock");
    home.write(
        ".aws/config",
        "[profile dev]\ncredential_process = printf x >> runs; printf '{\"AccessKeyId\":\"AKIDPROCESS\",\"SecretAccessKey\":\"process-secret\",\"SessionToken\":\"process-token\"}'\n",
    );
    let (base, server) = serve(vec![
        json(
            "403 Forbidden",
            r#"{"message":"The security token included in the request is expired"}"#,
        ),
        json("200 OK", r#"{"inputTokens":7}"#),
    ])
    .await;
    let gateway = CloudGateway::new(&base, CloudGatewayProtocol::Bedrock).unwrap();
    let client = AnthropicClient::new(String::new(), base)
        .with_cloud_gateway(Some(gateway))
        .with_aws_credentials(Some(std::sync::Arc::new(
            home.provider(&[("AWS_PROFILE", "dev")], None),
        )));
    let messages = hello();
    let request = Request {
        system: "fixture",
        tools: &[],
        messages: &messages,
    };
    assert_eq!(client.count_input_tokens(&request).await.unwrap(), Some(7));
    assert_eq!(home.runs("runs"), 2);
    let requests: Vec<_> = server
        .await
        .unwrap()
        .into_iter()
        .map(|request| request.to_ascii_lowercase())
        .collect();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert!(request.starts_with("post /model/"), "{request}");
        assert!(
            request.contains("authorization: aws4-hmac-sha256 credential=akidprocess/"),
            "{request}"
        );
        assert!(request.contains("/us-west-2/bedrock/aws4_request, signedheaders="));
        assert!(request.contains("x-amz-security-token: process-token"));
        assert!(request.contains("\r\nx-amz-date: "));
        assert!(!request.contains("process-secret"));
        assert!(!request.contains("x-api-key"));
    }
}

#[tokio::test]
async fn a_valid_sts_caller_identity_skips_aws_auth_refresh() {
    let home = AwsHome::new("sts");
    let (sts, server) = serve(vec![json("200 OK", "{}")]).await;
    let provider = home.provider(
        &[
            ("AWS_ACCESS_KEY_ID", "AKIDENV"),
            ("AWS_SECRET_ACCESS_KEY", "env-secret"),
            ("AWS_ENDPOINT_URL_STS", &sts),
        ],
        Some("printf x >> refreshes"),
    );
    provider.reject().await.unwrap();
    assert_eq!(home.runs("refreshes"), 0);
    let request = server.await.unwrap().remove(0).to_ascii_lowercase();
    assert!(request.starts_with("post / http/1.1\r\n"), "{request}");
    assert!(request.contains("/us-west-2/sts/aws4_request"), "{request}");
    assert!(request.ends_with("action=getcalleridentity&version=2011-06-15"));
    assert!(!request.contains("env-secret"));
}

#[tokio::test]
async fn sso_profiles_exchange_the_cached_token_for_role_credentials() {
    let home = AwsHome::new("sso");
    home.write(
        ".aws/config",
        "[profile sso]\nsso_start_url = https://example.awsapps.com/start\nsso_region = eu-west-1\nsso_account_id = 111122223333\nsso_role_name = Dev\n",
    );
    home.write(
        ".aws/sso/cache/e8be5486177c5b5392bd9aa76563515b29358e6e.json",
        r#"{"accessToken":"sso-access-token","expiresAt":"2999-01-01T00:00:00Z"}"#,
    );
    let (portal, server) = serve(vec![json(
        "200 OK",
        r#"{"roleCredentials":{"accessKeyId":"AKIDSSO","secretAccessKey":"sso-secret","sessionToken":"sso-session","expiration":32503680000000}}"#,
    )])
    .await;
    let credentials = home
        .provider(
            &[("AWS_PROFILE", "sso"), ("AWS_ENDPOINT_URL_SSO", &portal)],
            None,
        )
        .credentials()
        .await
        .unwrap();
    assert_eq!(credentials.access_key_id, "AKIDSSO");
    assert_eq!(credentials.session_token.as_deref(), Some("sso-session"));
    assert_eq!(
        credentials.expiration,
        Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(32_503_680_000))
    );
    let request = server.await.unwrap().remove(0).to_ascii_lowercase();
    assert!(
        request.starts_with(
            "get /federation/credentials?role_name=dev&account_id=111122223333 http/1.1\r\n"
        ),
        "{request}"
    );
    assert!(request.contains("x-amz-sso_bearer_token: sso-access-token"));
}
