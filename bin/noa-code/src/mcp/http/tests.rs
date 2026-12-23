use std::time::Duration;

use noa_code_core::encode_base64;
use noa_code_tools::mcp::{AuthenticationAction, AuthenticationError, MODERN_PROTOCOL};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::mcp::headers::Helper;
use crate::mcp::http::connection::routing_header_value;
use crate::mcp::http::listeners::NotificationReopens;
use crate::mcp::http::wire::{legacy_endpoint, session_header};

use super::*;

#[test]
fn notification_stream_stops_after_three_quick_reopens() {
    let mut reopens = NotificationReopens::default();
    let retry = Duration::from_millis(250);
    let open_for = Duration::from_secs(10);
    let mut closed = Instant::now();
    for _ in 0..3 {
        let delay = reopens.delay(closed, open_for, retry).unwrap();
        assert_eq!(delay, retry);
        let reopened = closed + delay;
        reopens.recent.push_back(reopened);
        closed = reopened + open_for;
    }
    assert_eq!(reopens.delay(closed, open_for, retry), None);
}

#[test]
fn notification_stream_waits_six_hours_after_five_reopens_within_an_hour() {
    let mut reopens = NotificationReopens::default();
    let retry = Duration::from_millis(100);
    let open_for = Duration::from_secs(20);
    let mut closed = Instant::now();
    for _ in 0..5 {
        let delay = reopens.delay(closed, open_for, retry).unwrap();
        assert_eq!(delay, retry);
        let reopened = closed + delay;
        reopens.recent.push_back(reopened);
        closed = reopened + open_for;
    }
    let delay = reopens.delay(closed, open_for, retry).unwrap();
    assert_eq!(delay, Duration::from_secs(6 * 60 * 60));
    let reopened = closed + delay;
    reopens.recent.push_back(reopened);
    assert_eq!(
        reopens.delay(reopened + open_for, open_for, retry),
        Some(retry)
    );
    assert_eq!(reopens.recent.len(), 1);
}

#[test]
fn a_stable_notification_stream_resets_the_quick_close_count() {
    let mut reopens = NotificationReopens::default();
    let retry = Duration::from_secs(1);
    let closed = Instant::now();
    for _ in 0..3 {
        assert_eq!(reopens.delay(closed, Duration::ZERO, retry), Some(retry));
    }
    let stable = Duration::from_secs(11);
    assert_eq!(reopens.delay(closed + stable, stable, retry), Some(retry));
    for _ in 0..3 {
        assert_eq!(
            reopens.delay(closed + stable, Duration::ZERO, retry),
            Some(retry)
        );
    }
    assert_eq!(reopens.delay(closed + stable, Duration::ZERO, retry), None);
}

#[tokio::test]
async fn dynamic_headers_override_static_headers_and_classify_authentication_failures() {
    use crate::mcp::{Definition, RemoteKind, headers};

    let workspace = noa_code_tools::tempdir().unwrap();
    let url = "https://fixture.invalid/mcp";
    let definition = Definition::new(json!({
        "type":"http","url":url,
        "headersHelper":r#"printf '{"authorization":"fresh-%s"}' "$CLAUDE_CODE_MCP_SERVER_NAME""#
    }), "dynamic", false).unwrap();
    let helper = Helper::configured(
        &definition,
        RemoteKind::Http(Kind::Http),
        "fixture",
        url,
        workspace.path(),
        headers::Scope {
            config_home: None,
            trust_file: None,
            warn_untrusted: false,
        },
    )
    .unwrap();
    let remote = Remote::new(
        Kind::Http,
        url,
        [
            ("Authorization".into(), "stale".into()),
            ("X-Static".into(), "preserved".into()),
        ],
        None,
    )
    .unwrap()
    .with_helper(helper);
    let connection = remote.authorized_connection().await.unwrap();
    let request = connection
        .post_request(&json!({"method":"tools/call"}), &[])
        .build()
        .unwrap();
    assert_eq!(request.headers()["authorization"], "fresh-fixture");
    assert!(request.headers()["authorization"].is_sensitive());
    assert_eq!(request.headers()["x-static"], "preserved");
    for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
        for (tool_call, expected) in [
            (true, AuthenticationAction::RefreshHelper),
            (false, AuthenticationAction::HelperRejected),
        ] {
            let error = connection.status(status, tool_call).unwrap_err();
            let auth = error
                .get_ref()
                .unwrap()
                .downcast_ref::<AuthenticationError>()
                .unwrap();
            assert_eq!(auth.action, expected);
            assert_eq!(auth.http_status, status.as_u16());
        }
    }
}

#[test]
fn post_carries_configured_headers_and_only_the_negotiated_session_headers() {
    let remote = Remote::new(
        Kind::Http,
        "https://fixture.test/mcp?route=example",
        [("X-Example".into(), "test".into())],
        None,
    )
    .unwrap();
    let mut session = remote.connection();
    let init = json!({"jsonrpc":"2.0","method":"initialize","id":1});
    let request = session.post_request(&init, &[]).build().unwrap();
    assert_eq!(request.method(), Method::POST);
    assert_eq!(request.url().query(), Some("route=example"));
    assert_eq!(
        request.headers()[ACCEPT],
        "application/json, text/event-stream"
    );
    assert_eq!(request.headers()[CONTENT_TYPE], JSON);
    assert_eq!(request.headers()["x-example"], "test");
    assert!(request.headers()["x-example"].is_sensitive());
    assert!(!request.headers().contains_key(SESSION));
    assert!(!request.headers().contains_key(VERSION));
    session.set_protocol("2025-11-25");
    session.session = Some(session_header(&HeaderValue::from_static("fixture-session")).unwrap());
    let list = json!({"jsonrpc":"2.0","method":"tools/list","id":2});
    let request = session.post_request(&list, &[]).build().unwrap();
    assert_eq!(request.headers()[SESSION], "fixture-session");
    assert_eq!(request.headers()[VERSION], "2025-11-25");
    assert_eq!(
        serde_json::from_slice::<Value>(request.body().unwrap().as_bytes().unwrap()).unwrap(),
        list,
    );
}

#[tokio::test]
async fn a_gateway_headers_helper_allows_oauth_authentication_to_be_requested() {
    use crate::mcp::{Definition, RemoteKind, headers};

    let workspace = noa_code_tools::tempdir().unwrap();
    let url = "https://fixture.invalid/mcp";
    let definition = Definition::new(
        json!({
            "type":"http", "url":url,
            "headersHelper":r#"printf '%s' '{"X-MCP-Gateway":"fixture"}'"#
        }),
        "dynamic",
        false,
    )
    .unwrap();
    let helper = Helper::configured(
        &definition,
        RemoteKind::Http(Kind::Http),
        "fixture",
        url,
        workspace.path(),
        headers::Scope {
            config_home: None,
            trust_file: None,
            warn_untrusted: false,
        },
    )
    .unwrap();
    let remote = Remote::new(Kind::Http, url, [], None)
        .unwrap()
        .with_helper(helper);
    let connection = remote.authorized_connection().await.unwrap();
    assert_eq!(connection.remote.headers["x-mcp-gateway"], "fixture");
    for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
        let error = connection.status(status, false).unwrap_err();
        let auth = error
            .get_ref()
            .unwrap()
            .downcast_ref::<AuthenticationError>()
            .unwrap();
        assert_eq!(auth.action, AuthenticationAction::Authenticate);
    }
}

#[test]
fn modern_http_routing_headers_match_each_request_and_encode_resource_names() {
    let remote = Remote::new(Kind::Http, "https://fixture.test/mcp", [], None).unwrap();
    let mut connection = remote.connection();
    connection.set_protocol(MODERN_PROTOCOL);
    for (method, params, expected) in [
        ("server/discover", json!({}), None),
        ("tools/list", json!({}), None),
        ("tools/call", json!({"name":"lookup"}), Some("lookup")),
        ("prompts/get", json!({"name":"review"}), Some("review")),
        ("tasks/get", json!({"taskId":"build-42"}), Some("build-42")),
        (
            "tasks/update",
            json!({"taskId":"build-42"}),
            Some("build-42"),
        ),
        (
            "tasks/cancel",
            json!({"taskId":"build-42"}),
            Some("build-42"),
        ),
        (
            "resources/read",
            json!({"uri":"fixture:日本"}),
            Some("=?base64?Zml4dHVyZTrml6XmnKw=?="),
        ),
    ] {
        let request = connection
            .post_request(&json!({"method":method,"params":params}), &[])
            .build()
            .unwrap();
        assert_eq!(request.headers()[VERSION], MODERN_PROTOCOL);
        assert_eq!(request.headers()[MCP_METHOD], method);
        assert!(!request.headers().contains_key(SESSION));
        assert_eq!(
            request
                .headers()
                .get(MCP_NAME)
                .map(|value| value.to_str().unwrap()),
            expected
        );
    }
    for value in ["=?base64?literal?=", " value ", "a\nb"] {
        assert_eq!(
            routing_header_value(value),
            format!("=?base64?{}?=", encode_base64(value.as_bytes()))
        );
    }
}

#[test]
fn mirrored_http_headers_are_encoded_and_scoped_to_modern_tool_calls() {
    let remote = Remote::new(Kind::Http, "https://fixture.test/mcp", [], None).unwrap();
    let mut connection = remote.connection();
    let call = json!({"method":"tools/call","params":{
        "name":"lookup","arguments":{"region":"日本\n west ","preview":false}
    }});
    let headers = [
        ("mcp-param-region".into(), "日本\n west ".into()),
        ("mcp-param-preview".into(), "false".into()),
    ];
    connection.set_protocol(MODERN_PROTOCOL);
    let request = connection.post_request(&call, &headers).build().unwrap();
    assert_eq!(
        request.headers()["mcp-param-region"],
        "=?base64?5pel5pysCiB3ZXN0IA==?="
    );
    assert_eq!(request.headers()["mcp-param-preview"], "false");
    assert!(request.headers()["mcp-param-region"].is_sensitive());
    assert_eq!(
        serde_json::from_slice::<Value>(request.body().unwrap().as_bytes().unwrap()).unwrap(),
        call,
    );
    let list = connection
        .post_request(&json!({"method":"tools/list"}), &headers)
        .build()
        .unwrap();
    assert!(!list.headers().contains_key("mcp-param-region"));
    connection.set_protocol("2025-11-25");
    let legacy = connection.post_request(&call, &headers).build().unwrap();
    assert!(!legacy.headers().contains_key("mcp-param-region"));
}

#[test]
fn legacy_endpoint_resolves_relative_urls_and_rejects_other_origins() {
    let url = endpoint("https://fixture.test/bridge/events").unwrap();
    assert_eq!(
        legacy_endpoint(&url, "../rpc?session=example")
            .unwrap()
            .as_str(),
        "https://fixture.test/rpc?session=example",
    );
    for endpoint in [
        "http://fixture.test/rpc",
        "https://fixture.test:444/rpc",
        "//different.test/rpc",
        "https://example@fixture.test/rpc",
    ] {
        assert!(legacy_endpoint(&url, endpoint).is_err(), "{endpoint}");
    }
}

#[test]
fn transport_headers_cannot_be_overridden() {
    for name in [
        "Accept",
        "Content-Type",
        "Host",
        "MCP-Session-ID",
        "Last-Event-ID",
        "Mcp-Method",
        "Mcp-Name",
        "Mcp-Param-Region",
    ] {
        assert!(header_name(name).is_err(), "{name}");
    }
    assert!(session_header(&HeaderValue::from_static("contains spaces")).is_err());
    assert!(session_header(&HeaderValue::from_static("")).is_err());
}
