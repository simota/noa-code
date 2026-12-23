use crate::support::attributes::attr_str;
use crate::support::cli::run_print;
use crate::support::collector::OtlpCollector;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::fake_anthropic::sse_text_reply;
use serde_json::json;
use std::time::{Duration, Instant};

#[test]
fn otel_content_max_length_and_attribute_value_length_limit_truncate_content() {
    let dir = noa_code_tools::tempdir().unwrap();
    let long_prompt = "P".repeat(120);
    let long_reply = "R".repeat(120);
    let anthropic = FakeAnthropic::start(vec![sse_text_reply(&long_reply)]);
    let collector1 = OtlpCollector::start();

    let out1 = run_print(
        dir.path(),
        &anthropic,
        &long_prompt,
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &collector1.url()),
            ("OTEL_LOG_USER_PROMPTS", "1"),
            ("CLAUDE_CODE_OTEL_CONTENT_MAX_LENGTH", "45"),
        ],
    );
    assert!(out1.status.success());
    let prompts1 = collector1.log_records("claude_code.user_prompt");
    let p_val1 = attr_str(prompts1[0].1["attributes"].as_array().unwrap(), "prompt").unwrap();
    assert!(p_val1.encode_utf16().count() <= 45, "got {p_val1}");
    assert!(p_val1.contains("[TRUNCATED"));

    let collector2 = OtlpCollector::start();
    let out2 = run_print(
        dir.path(),
        &anthropic,
        &long_prompt,
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &collector2.url()),
            ("OTEL_LOG_USER_PROMPTS", "1"),
            ("CLAUDE_CODE_OTEL_CONTENT_MAX_LENGTH", "200"),
            ("OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT", "35"),
        ],
    );
    assert!(out2.status.success());
    let prompts2 = collector2.log_records("claude_code.user_prompt");
    let p_val2 = attr_str(prompts2[0].1["attributes"].as_array().unwrap(), "prompt").unwrap();
    assert!(p_val2.encode_utf16().count() <= 35, "got {p_val2}");
    assert!(p_val2.contains("[TRUNCATED"));
}

#[test]
fn otel_diag_stderr_reports_export_errors_only_when_enabled() {
    let dir = noa_code_tools::tempdir().unwrap();
    let anthropic = FakeAnthropic::start(vec![sse_text_reply("ok")]);
    let failing_collector = OtlpCollector::with_status(500);

    let silent = run_print(
        dir.path(),
        &anthropic,
        "hi",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &failing_collector.url()),
        ],
    );
    assert!(silent.status.success());
    assert!(
        !String::from_utf8_lossy(&silent.stderr).contains("[3P telemetry]"),
        "stderr should stay silent without CLAUDE_CODE_OTEL_DIAG_STDERR"
    );

    let loud = run_print(
        dir.path(),
        &anthropic,
        "hi",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &failing_collector.url()),
            ("CLAUDE_CODE_OTEL_DIAG_STDERR", "1"),
        ],
    );
    assert!(loud.status.success());
    let stderr = String::from_utf8_lossy(&loud.stderr);
    assert!(stderr.contains("[3P telemetry]"), "got stderr: {stderr}");
    assert!(stderr.contains("500"), "got stderr: {stderr}");
}

#[test]
fn otel_flush_and_shutdown_timeouts_bound_stalled_collector() {
    let dir = noa_code_tools::tempdir().unwrap();
    let anthropic = FakeAnthropic::start(vec![sse_text_reply("fast reply")]);
    let slow_collector = OtlpCollector::with_delay(Duration::from_secs(5));

    let started = Instant::now();
    let out = run_print(
        dir.path(),
        &anthropic,
        "hi",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &slow_collector.url()),
            ("CLAUDE_CODE_OTEL_FLUSH_TIMEOUT_MS", "150"),
            ("CLAUDE_CODE_OTEL_SHUTDOWN_TIMEOUT_MS", "150"),
            ("CLAUDE_CODE_OTEL_DIAG_STDERR", "1"),
        ],
    );
    let elapsed = started.elapsed();
    assert!(out.status.success());
    assert!(
        elapsed < Duration::from_secs(3),
        "expected bounded timeout, took {elapsed:?}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("flush timed out after 150ms"),
        "expected flush timeout diagnostic in stderr: {stderr}"
    );
}

#[test]
fn otel_headers_helper_injects_dynamic_headers_and_blocks_export_on_failure() {
    let dir = noa_code_tools::tempdir().unwrap();
    let anthropic = FakeAnthropic::start(vec![sse_text_reply("ok")]);
    let collector = OtlpCollector::start();
    let settings_ok = json!({
        "otelHeadersHelper": r#"printf '{"Authorization":"Bearer dynamic-tok","X-Team":"telemetry"}'"#
    })
    .to_string();

    let out = run_print(
        dir.path(),
        &anthropic,
        "hi",
        &["--settings", &settings_ok],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &collector.url()),
            ("CLAUDE_CODE_OTEL_HEADERS_HELPER_DEBOUNCE_MS", "60000"),
        ],
    );
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let reqs = collector.requests();
    assert!(!reqs.is_empty());
    for req in &reqs {
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer dynamic-tok")
        );
        assert_eq!(
            req.headers.get("x-team").map(String::as_str),
            Some("telemetry")
        );
    }

    let collector_fail = OtlpCollector::start();
    let settings_bad = json!({
        "otelHeadersHelper": "exit 1"
    })
    .to_string();
    let fail_out = run_print(
        dir.path(),
        &anthropic,
        "hi",
        &["--settings", &settings_bad],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &collector_fail.url()),
        ],
    );
    assert!(fail_out.status.success());
    assert!(
        collector_fail.requests().is_empty(),
        "failed otelHeadersHelper must prevent exports"
    );
    assert!(
        String::from_utf8_lossy(&fail_out.stderr).contains("otelHeadersHelper failed"),
        "expected helper failure message on stderr"
    );
}
