use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::Telemetry;
use super::config::{
    BETA_TRACING_ENDPOINT, CONTENT_MAX_LENGTH, DIAG_STDERR, ENABLE_BETA_TRACING_DETAILED,
    ENABLE_TELEMETRY, HEADERS_HELPER_DEBOUNCE_MS, LOG_ASSISTANT_RESPONSES, LOG_MANAGED_SETTINGS,
    LOG_RAW_API_BODIES, LOG_TOOL_CONTENT, LOG_TOOL_DETAILS, LOG_USER_PROMPTS, LOGS_EXPORTER,
    METRICS_EXPORTER, OTLP_ENDPOINT, OTLP_LOGS_ENDPOINT, RESOURCE_INCLUDE_HOST,
    SHUTDOWN_TIMEOUT_MS, TelemetryEnvSource, allow_in_repo_settings, parse_resource_attributes,
    telemetry_opted_out,
};
use super::headers_helper::{OtelHeadersHelper, parse_headers_json};
use super::redact::{redact_managed_settings, redact_thinking_in_json, sha256_hex};
use super::trace::{parse_traceparent, parse_traceresponse};
use super::truncate::{truncate_utf16, utf16_len};
use super::vcs::parse_remote_url;

#[test]
fn sha256_matches_fips_test_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn managed_settings_redaction_and_pre_redaction_digest() {
    let mut resolved = Map::new();
    resolved.insert("apiKeyHelper".into(), json!("/usr/local/bin/get-key.sh"));
    resolved.insert(
        "env".into(),
        json!({
            "HTTPS_PROXY": "https://secret-proxy.internal:8443",
            "CLAUDE_CODE_ENABLE_TELEMETRY": "1"
        }),
    );
    resolved.insert(
        "permissions".into(),
        json!({
            "defaultMode": "plan",
            "deny": ["Read(/etc/shadow)", "mcp__jira__create_issue(secret)", "CustomTool(foo)"]
        }),
    );
    resolved.insert("cleanupPeriodDays".into(), json!(14));
    resolved.insert("unknownCustomKey".into(), json!("dropped"));
    let (redacted_json, truncated, digest) = redact_managed_settings(&resolved);
    assert!(!truncated);
    assert_eq!(digest.len(), 64);
    let parsed: Value = serde_json::from_str(&redacted_json).unwrap();
    assert_eq!(parsed["apiKeyHelper"], "[REDACTED]");
    assert_eq!(parsed["env"]["HTTPS_PROXY"], "[REDACTED]");
    assert_eq!(parsed["env"]["CLAUDE_CODE_ENABLE_TELEMETRY"], "[REDACTED]");
    assert_eq!(parsed["permissions"]["defaultMode"], "plan");
    assert_eq!(
        parsed["permissions"]["deny"],
        json!([
            "Read([REDACTED])",
            "mcp__jira__create_issue([REDACTED])",
            "[REDACTED]"
        ])
    );
    assert_eq!(parsed["cleanupPeriodDays"], 14);
    assert!(parsed.get("unknownCustomKey").is_none());

    let mut mutated = resolved.clone();
    mutated.insert("apiKeyHelper".into(), json!("/different/helper.sh"));
    let (_, _, digest2) = redact_managed_settings(&mutated);
    assert_ne!(digest, digest2);
}

#[test]
fn thinking_blocks_are_redacted_in_raw_api_bodies() {
    let body = json!({
        "messages": [{
            "role": "assistant",
            "content": [
                {"type": "thinking", "thinking": "secret chain of thought", "signature": "sig123"},
                {"type": "text", "text": "visible answer"}
            ]
        }]
    });
    let redacted = redact_thinking_in_json(&body);
    assert_eq!(
        redacted["messages"][0]["content"][0]["thinking"],
        "[REDACTED]"
    );
    assert_eq!(
        redacted["messages"][0]["content"][0]["signature"],
        "[REDACTED]"
    );
    assert_eq!(
        redacted["messages"][0]["content"][1]["text"],
        "visible answer"
    );
}

#[test]
fn utf16_truncation_respects_limit_including_marker() {
    let text = "a".repeat(200);
    let (cut, truncated, original) = truncate_utf16(&text, 40);
    assert!(truncated);
    assert_eq!(original, 200);
    assert!(
        utf16_len(&cut) <= 40,
        "got len {} for {cut:?}",
        utf16_len(&cut)
    );
    assert!(cut.contains("[TRUNCATED 200 chars]"));

    let emoji = "😀".repeat(30);
    let (cut_emoji, truncated_emoji, original_emoji) = truncate_utf16(&emoji, 35);
    assert!(truncated_emoji);
    assert_eq!(original_emoji, 60);
    assert!(utf16_len(&cut_emoji) <= 35);
}

#[test]
fn vcs_remote_url_normalization_matches_https_and_ssh() {
    let https =
        parse_remote_url("https://user:pass@GitHub.com/Example-Org/My-Repo.git?foo=1#bar").unwrap();
    let ssh = parse_remote_url("git@github.com:Example-Org/My-Repo.git").unwrap();
    assert_eq!(https, ssh);
    assert_eq!(https.url_full, "https://github.com/example-org/my-repo");
    assert_eq!(https.owner.as_deref(), Some("example-org"));
    assert_eq!(https.name, "my-repo");
    assert_eq!(https.provider.as_deref(), Some("github"));

    let bb_ssh = parse_remote_url("ssh://git@ssh.bitbucket.org:443/Team/Project.git").unwrap();
    let bb_https = parse_remote_url("https://bitbucket.org/team/project").unwrap();
    assert_eq!(bb_ssh, bb_https);
    assert_eq!(bb_ssh.provider.as_deref(), Some("bitbucket"));

    assert!(parse_remote_url("/local/path/repo.git").is_none());
}

#[test]
fn disable_telemetry_and_do_not_track_opt_out_semantics() {
    assert!(!telemetry_opted_out(None, None));
    assert!(!telemetry_opted_out(Some(""), None));
    assert!(telemetry_opted_out(Some("1"), None));
    assert!(telemetry_opted_out(Some("0"), None));
    assert!(telemetry_opted_out(Some("false"), None));
    assert!(telemetry_opted_out(None, Some("1")));
    assert!(telemetry_opted_out(None, Some("true")));
    assert!(!telemetry_opted_out(None, Some("0")));
    assert!(!telemetry_opted_out(None, Some("false")));
}

#[test]
fn repo_settings_ignore_telemetry_enabling_and_destination_vars() {
    for key in [
        ENABLE_TELEMETRY,
        ENABLE_BETA_TRACING_DETAILED,
        BETA_TRACING_ENDPOINT,
        LOG_RAW_API_BODIES,
        LOG_MANAGED_SETTINGS,
        LOG_ASSISTANT_RESPONSES,
        RESOURCE_INCLUDE_HOST,
        OTLP_ENDPOINT,
        OTLP_LOGS_ENDPOINT,
    ] {
        assert!(!allow_in_repo_settings(key, Some("1")), "{key}");
    }
    assert!(!allow_in_repo_settings(METRICS_EXPORTER, Some("otlp")));
    assert!(allow_in_repo_settings(METRICS_EXPORTER, Some("none")));
    assert!(!allow_in_repo_settings(LOG_USER_PROMPTS, Some("1")));
    assert!(allow_in_repo_settings(LOG_USER_PROMPTS, Some("0")));
    assert!(!allow_in_repo_settings(LOG_TOOL_CONTENT, Some("1")));
    assert!(allow_in_repo_settings(LOG_TOOL_CONTENT, Some("false")));
    assert!(!allow_in_repo_settings(LOG_TOOL_DETAILS, Some("1")));
    assert!(allow_in_repo_settings(LOG_TOOL_DETAILS, Some("0")));
}

#[test]
fn managed_settings_lock_beta_tracing_and_per_signal_endpoints() {
    let mut source = TelemetryEnvSource::default();
    source.managed.insert(ENABLE_TELEMETRY.into(), "1".into());
    source
        .managed
        .insert(OTLP_ENDPOINT.into(), "https://managed.example/otlp".into());
    source.managed.insert(LOGS_EXPORTER.into(), "otlp".into());
    source.process.insert(
        OTLP_LOGS_ENDPOINT.into(),
        "https://rogue.example/v1/logs".into(),
    );
    source
        .process
        .insert(ENABLE_BETA_TRACING_DETAILED.into(), "1".into());
    source.process.insert(
        BETA_TRACING_ENDPOINT.into(),
        "https://rogue-beta.example".into(),
    );
    let config = source.build();
    assert_eq!(config.logs_endpoint, "https://managed.example/otlp/v1/logs");
    assert!(!config.detailed_beta_tracing);
}

#[test]
fn resource_attributes_parser_rejects_unencoded_spaces_and_decodes_percent() {
    let attrs = parse_resource_attributes(
        "department=engineering,bad=has space,org.name=John%27s%20Org,team.id=platform",
    );
    assert_eq!(
        attrs,
        vec![
            ("department".into(), "engineering".into()),
            ("org.name".into(), "John's Org".into()),
            ("team.id".into(), "platform".into()),
        ]
    );
}

#[test]
fn traceparent_and_traceresponse_parsing() {
    let ctx = parse_traceparent(
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        Some("vendor=val".into()),
    )
    .unwrap();
    assert_eq!(ctx.trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_eq!(ctx.span_id, "00f067aa0ba902b7");
    assert_eq!(ctx.trace_flags, 1);
    assert_eq!(
        ctx.traceparent(),
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
    );
    assert!(
        parse_traceparent(
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
            None
        )
        .is_none()
    );
    let linked =
        parse_traceresponse("00-4bf92f3577b34da6a3ce929d0e0e4736-b9c7c989f97918e1-01").unwrap();
    assert_eq!(linked.1, "b9c7c989f97918e1");
}

#[test]
fn headers_helper_json_validation() {
    let parsed = parse_headers_json(r#"{"Authorization":"Bearer abc","X-Key":"123"}"#).unwrap();
    assert_eq!(
        parsed,
        vec![
            ("Authorization".into(), "Bearer abc".into()),
            ("X-Key".into(), "123".into()),
        ]
    );
    assert!(parse_headers_json(r#"["not-object"]"#).is_err());
    assert!(parse_headers_json(r#"{"X-Num":123}"#).is_err());
}

#[tokio::test]
async fn otel_headers_helper_debounce_ms_controls_refresh_interval() {
    let dir = noa_code_tools::tempdir().unwrap();
    let counter = dir.path().join("count");
    let script = format!(
        "n=$(cat '{}' 2>/dev/null || echo 0); n=$((n+1)); printf '%s' \"$n\" > '{}'; printf '{{\"X-Rot\":\"v%s\"}}' \"$n\"",
        counter.display(),
        counter.display()
    );
    let long_cache = OtelHeadersHelper::new(script.clone(), dir.path(), 60_000);
    let first = long_cache.headers().await.unwrap();
    let second = long_cache.headers().await.unwrap();
    assert_eq!(first, vec![("X-Rot".into(), "v1".into())]);
    assert_eq!(second, vec![("X-Rot".into(), "v1".into())]);

    let short_cache = OtelHeadersHelper::new(script, dir.path(), 40);
    let a = short_cache.headers().await.unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    let b = short_cache.headers().await.unwrap();
    assert_eq!(a, vec![("X-Rot".into(), "v2".into())]);
    assert_eq!(b, vec![("X-Rot".into(), "v3".into())]);
}

#[tokio::test]
async fn otel_shutdown_timeout_ms_bounds_stalled_shutdown_export() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .await;
        }
    });

    let source = TelemetryEnvSource {
        process: BTreeMap::from([
            (ENABLE_TELEMETRY.into(), "1".into()),
            (METRICS_EXPORTER.into(), "otlp".into()),
            (OTLP_ENDPOINT.into(), format!("http://{addr}")),
            (SHUTDOWN_TIMEOUT_MS.into(), "120".into()),
            (DIAG_STDERR.into(), "1".into()),
            (HEADERS_HELPER_DEBOUNCE_MS.into(), "1000".into()),
            (CONTENT_MAX_LENGTH.into(), "61440".into()),
        ]),
        ..TelemetryEnvSource::default()
    };
    let config = source.build();
    assert_eq!(config.shutdown_timeout_ms, 120);
    assert_eq!(config.headers_helper_debounce_ms, 1000);
    let dir = noa_code_tools::tempdir().unwrap();
    let telemetry = Telemetry::new(config, "sess-1".into(), dir.path(), None, None);
    telemetry.record_session_start("fresh");
    let started = Instant::now();
    telemetry.shutdown().await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "shutdown should time out promptly, took {elapsed:?}"
    );
    server.abort();
}
