use super::*;

#[tokio::test]
async fn gateway_reader_supplies_one_connection_for_an_in_flight_request() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();
    let client = AnthropicClient::new(String::new(), DEFAULT_BASE_URL.into()).with_gateway_reader(
        Some(Arc::new(move || {
            let index = counter.fetch_add(1, Ordering::Relaxed);
            Ok(GatewayConnection {
                base_url: format!("https://gateway-{index}.example.test"),
                cloud_gateway: None,
                api_key: format!("key-{index}-fixture"),
                custom_headers: format!("X-Tenant: tenant-{index}-fixture"),
                auth_token: String::new(),
                api_key_source: None,
                aws_credentials: None,
                model_availability: ModelAvailability::default(),
            })
        })),
    );
    let first = client.gateway_snapshot(None).unwrap();
    let second = client.gateway_snapshot(None).unwrap();
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    for (index, snapshot) in [first, second].into_iter().enumerate() {
        snapshot
            .post_model_request(&request, "", None, |builder| {
                let built = builder.build().unwrap();
                assert_eq!(
                    built.url().host_str().unwrap(),
                    format!("gateway-{index}.example.test")
                );
                assert_eq!(built.headers()["x-api-key"], format!("key-{index}-fixture"));
                assert_eq!(
                    built.headers()["x-tenant"],
                    format!("tenant-{index}-fixture")
                );
                std::future::ready(Ok(()))
            })
            .await
            .unwrap();
    }
    assert_eq!(reads.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn custom_headers_add_gateway_auth_and_redact_error_details() {
    let client = AnthropicClient::new(String::new(), "https://gateway.example.test/api/".into())
        .with_custom_headers(
            "X-Label: auth\nAuthorization: Bearer auth-fixture\nX-Gateway-Key: gateway-fixture\n\
                 Anthropic-Version: 2026-01-01\nContent-Type: text/plain\nAnthropic-Beta: ignored\n\
                 X-Tag: first\nx-tag: second: part\nX-Tag: third\nX-Empty:\nX-Latin: café"
                .into(),
        );
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    let error = client
        .post_model_request(&request, "", None, |builder| {
            let built = builder.build().unwrap();
            assert_eq!(
                built.url().as_str(),
                "https://gateway.example.test/api/v1/messages"
            );
            let headers = built.headers();
            assert_eq!(headers["authorization"], "Bearer auth-fixture");
            assert_eq!(headers["x-tag"], "second: part");
            assert_eq!(headers["x-empty"], "");
            assert_eq!(headers["x-latin"].as_bytes(), b"caf\xe9");
            assert_eq!(headers["anthropic-version"], "2026-01-01");
            assert_eq!(headers["content-type"], "application/json");
            assert_eq!(headers["anthropic-beta"], FALLBACK_BETA);
            assert!(!headers.contains_key("x-api-key"));
            assert!(headers["x-gateway-key"].is_sensitive());
            std::future::ready(Err::<(), _>(ModelError::Http {
                status: 403,
                body: "auth-fixture gateway-fixture".into(),
                retry_after: None,
            }))
        })
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "HTTP 403: [redacted] [redacted]");
}

#[tokio::test]
async fn bearer_auth_works_alone_and_with_an_api_key_or_custom_authorization() {
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    for (key, configured, authorization) in [
        ("", "", "Bearer token-fixture"),
        ("key-fixture", "", "Bearer token-fixture"),
        (
            "",
            "authorization: Basic override-fixture",
            "Basic override-fixture",
        ),
    ] {
        let client = AnthropicClient::new(key.into(), DEFAULT_BASE_URL.into())
            .with_auth_token("token-fixture".into())
            .with_custom_headers(configured.into());
        let error = client
            .post_model_request(&request, "", None, |builder| {
                let built = builder.build().unwrap();
                let headers = built.headers();
                assert_eq!(headers["authorization"], authorization);
                assert!(headers["authorization"].is_sensitive());
                assert_eq!(
                    headers
                        .get("x-api-key")
                        .map(|value| value.to_str().unwrap()),
                    (!key.is_empty()).then_some(key)
                );
                let credential = authorization.split_once(' ').unwrap().1;
                std::future::ready(Err::<(), _>(ModelError::Protocol(format!(
                    "{authorization}: {credential}"
                ))))
            })
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "protocol: [redacted]: [redacted]");
    }
}

#[tokio::test]
async fn helper_authentication_refreshes_once_and_redacts_both_keys() {
    struct Fixture {
        sends_api_key: bool,
        refresh_on_forbidden: bool,
    }

    impl ApiKeySource for Fixture {
        fn sends_api_key(&self) -> bool {
            self.sends_api_key
        }

        fn refresh_on_forbidden(&self) -> bool {
            self.refresh_on_forbidden
        }

        fn key(&self, rejected: Option<Arc<str>>) -> ApiKeyFuture<'_> {
            Box::pin(async move {
                Ok(match rejected.as_deref() {
                    None => "old-fixture".into(),
                    Some("old-fixture") => "new-fixture".into(),
                    Some(_) => panic!("retried a refreshed credential"),
                })
            })
        }
    }

    let client = AnthropicClient::new(String::new(), DEFAULT_BASE_URL.into()).with_api_key_source(
        Some(Arc::new(Fixture {
            sends_api_key: true,
            refresh_on_forbidden: true,
        })),
    );
    let console = client.clone().with_api_key_source(Some(Arc::new(Fixture {
        sends_api_key: false,
        refresh_on_forbidden: true,
    })));
    let federated = client.clone().with_api_key_source(Some(Arc::new(Fixture {
        sends_api_key: false,
        refresh_on_forbidden: false,
    })));
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    let vertex = CloudGateway::new(
        "https://aiplatform.googleapis.com/v1",
        CloudGatewayProtocol::Vertex {
            project: "fixture-project".into(),
            region: "global".into(),
        },
    )
    .unwrap();
    let vertex = client.clone().with_cloud_gateway(Some(vertex));
    let google_cloud = client.clone().with_cloud_gateway(Some(
        CloudGateway::new(
            "https://google-cloud-proxy.invalid/gateway",
            CloudGatewayProtocol::ClaudeGoogleCloud {
                project: None,
                workspace: None,
                location: "global".into(),
                custom_base: true,
                skip_auth: false,
            },
        )
        .unwrap(),
    ));
    for (client, status, send_api_key, expected_calls) in [
        (client.clone(), 401, true, 2),
        (client, 403, true, 2),
        (console, 401, false, 2),
        (federated, 403, false, 1),
        (vertex.clone(), 401, false, 2),
        (vertex, 403, false, 1),
        (google_cloud.clone(), 401, false, 2),
        (google_cloud, 403, false, 1),
    ] {
        let mut calls = 0;
        let error = client
            .post_model_request(&request, "", None, |builder| {
                let built = builder.build().unwrap();
                let headers = built.headers();
                let key = ["old-fixture", "new-fixture"][calls];
                let api_key = headers.get("x-api-key");
                assert_eq!(
                    api_key.map(|value| value.to_str().unwrap()),
                    send_api_key.then_some(key)
                );
                assert_eq!(headers["authorization"], format!("Bearer {key}"));
                assert!(api_key.is_none_or(reqwest::header::HeaderValue::is_sensitive));
                assert!(headers["authorization"].is_sensitive());
                calls += 1;
                std::future::ready(Err::<(), _>(ModelError::Http {
                    status,
                    retry_after: None,
                    body: if expected_calls == 2 {
                        "old-fixture, new-fixture"
                    } else {
                        "old-fixture"
                    }
                    .into(),
                }))
            })
            .await
            .unwrap_err();
        assert_eq!(calls, expected_calls);
        let redacted = if expected_calls == 2 {
            "[redacted], [redacted]"
        } else {
            "[redacted]"
        };
        assert_eq!(error.to_string(), format!("HTTP {status}: {redacted}"));
    }
}

#[test]
fn invalid_bearer_token_is_rejected_without_printing_its_contents() {
    for token in ["token\nfixture", "token\rfixture", "token\u{200b}fixture"] {
        let error = gateway_headers_authenticate("Authorization: Basic override-fixture", token)
            .unwrap_err()
            .to_string();
        assert!(error.contains("ANTHROPIC_AUTH_TOKEN: invalid character at position 6"));
        assert!(!error.contains("fixture"));
    }
}

#[tokio::test]
async fn invalid_custom_headers_fail_before_sending_with_a_distinct_pair_position() {
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    for (configured, detail) in [
        (
            "X-Fixture: override\nX-Fixture: last\nX-Other: fixture\u{200b}",
            "distinct header 2 of 2: invalid value at character 8",
        ),
        (
            "Ignored line\nBad Name: fixture",
            "distinct header 1 of 1: invalid name",
        ),
        (
            "Content-Length: 1",
            "distinct header 1 of 1: request framing is set by the HTTP client",
        ),
    ] {
        let client = AnthropicClient::new("fixture-key".into(), DEFAULT_BASE_URL.into())
            .with_custom_headers(configured.into());
        let error = client
            .post_model_request(
                &request,
                "",
                None,
                |_| -> std::future::Ready<Result<(), ModelError>> {
                    panic!("invalid headers must fail before sending");
                },
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("protocol: Invalid ANTHROPIC_CUSTOM_HEADERS: {detail}")
        );
    }
}
