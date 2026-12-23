use super::*;

#[tokio::test]
async fn a_configured_client_certificate_that_cannot_load_fails_the_request() {
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into()).with_network(
        NetworkOptions::from_lookup(|name| {
            (name == "CLAUDE_CODE_CLIENT_CERT").then(|| "/nonexistent/noa-code-client".into())
        }),
    );
    let messages = [Message {
        role: Role::User,
        blocks: vec![Block::Text("hello".into())],
    }];
    let error = client
        .send(
            &Request {
                system: "",
                tools: &[],
                messages: &messages,
            },
            &mut |_| {},
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ModelError::Protocol(detail) if detail.contains("CLAUDE_CODE_CLIENT_CERT")),
        "{error}"
    );
}

#[test]
fn disabling_response_compression_asks_for_identity_encoding() {
    let accept = |client: &AnthropicClient| {
        client
            .request("", &json!({}), "", &RequestOverrides::default())
            .build()
            .unwrap()
            .headers()
            .get(ACCEPT_ENCODING)
            .map(|value| value.to_str().unwrap().to_owned())
    };
    assert_eq!(accept(&configured(DEFAULT_BASE_URL, &[])), None);
    assert_eq!(
        accept(&configured(
            DEFAULT_BASE_URL,
            &[(DISABLE_RESPONSE_COMPRESSION, "1")]
        ))
        .as_deref(),
        Some("identity")
    );
}

#[test]
fn large_direct_request_bodies_are_gzipped_unless_turned_off_or_routed_elsewhere() {
    let large = json!({"text": "a".repeat(network::GZIP_MINIMUM_BODY_BYTES)});
    let compress = |client: &AnthropicClient, body: &Value| {
        let request = client
            .request("", body, "", &RequestOverrides::default())
            .build()
            .unwrap();
        client.compress_body(request)
    };
    let sent = compress(&configured(DEFAULT_BASE_URL, &[]), &large);
    assert_eq!(sent.headers()[CONTENT_ENCODING], "gzip");
    let mut decoded = Vec::new();
    std::io::Read::read_to_end(
        &mut flate2::read::GzDecoder::new(sent.body().unwrap().as_bytes().unwrap()),
        &mut decoded,
    )
    .unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&decoded).unwrap(), large);
    let untouched = |sent: reqwest::Request| {
        !sent.headers().contains_key(CONTENT_ENCODING)
            && serde_json::from_slice::<Value>(sent.body().unwrap().as_bytes().unwrap()).is_ok()
    };
    assert!(untouched(compress(
        &configured(DEFAULT_BASE_URL, &[]),
        &json!({"text": "small"})
    )));
    for pairs in [
        &[(GZIP_REQUEST_BODIES, "0")][..],
        &[("HTTPS_PROXY", "http://proxy.test:8080")],
        &[(NODE_EXTRA_CA_CERTS, "/fixture/ca.pem")],
        &[("CLAUDE_CODE_CLIENT_CERT", "/fixture/client.pem")],
    ] {
        let pairs: &'static [(&'static str, &'static str)] = pairs;
        assert!(untouched(compress(
            &configured(DEFAULT_BASE_URL, pairs),
            &large
        )));
    }
    assert!(untouched(compress(
        &configured("https://gateway.example.test", &[]),
        &large
    )));
}

#[test]
fn a_new_cert_store_rebuilds_the_clients() {
    let default = configured(DEFAULT_BASE_URL, &[]);
    assert_eq!(default.cert_store, CertStore::default());
    let bundled = configured(DEFAULT_BASE_URL, &[(CERT_STORE, "bundled")]);
    assert_eq!(bundled.cert_store, CertStore::parse("bundled"));
    assert!(!Arc::ptr_eq(&default.scoped_http, &bundled.scoped_http));
}

#[test]
fn gateway_hint_headers_follow_the_connection_and_the_switch() {
    let class = |client: &AnthropicClient| {
        client
            .request("", &json!({}), "", &RequestOverrides::default())
            .build()
            .unwrap()
            .headers()
            .get("x-claude-code-request-class")
            .map(|value| value.to_str().unwrap().to_owned())
    };
    let switched = |base: &str, value: &'static str| {
        AnthropicClient::new("fixture".into(), base.into()).with_network(
            NetworkOptions::from_lookup(|name| {
                (name == GATEWAY_HINT_HEADERS).then(|| value.to_owned())
            }),
        )
    };
    let direct = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into());
    assert_eq!(class(&direct).as_deref(), Some("main"));
    let gateway = "https://gateway.example.test";
    assert_eq!(
        class(&AnthropicClient::new("fixture".into(), gateway.into())),
        None
    );
    assert_eq!(class(&switched(gateway, "1")).as_deref(), Some("main"));
    assert_eq!(class(&switched(DEFAULT_BASE_URL, "0")), None);
    let subagent = direct.clone().with_request_class(RequestClass::Subagent);
    assert_eq!(class(&subagent).as_deref(), Some("subagent"));
    assert_eq!(
        class(&direct.local_compaction_client()).as_deref(),
        Some("compaction")
    );
}
