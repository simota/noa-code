use crate::support::cli::base_cmd;
use crate::support::cli::run_print;
use crate::support::collector::OtlpCollector;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::fake_anthropic::sse_text_reply;
use serde_json::json;

#[test]
fn telemetry_disabled_by_default_and_enabled_by_env() {
    let dir = noa_code_tools::tempdir().unwrap();
    let anthropic = FakeAnthropic::start(vec![sse_text_reply("Hello there!")]);
    let collector = OtlpCollector::start();

    let off = run_print(
        dir.path(),
        &anthropic,
        "hi",
        &[],
        &[
            ("OTEL_METRICS_EXPORTER", "otlp"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &collector.url()),
        ],
    );
    assert!(
        off.status.success(),
        "{:?}",
        String::from_utf8_lossy(&off.stderr)
    );
    assert!(collector.requests().is_empty());

    std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
    std::fs::write(
        dir.path().join(".claude/settings.json"),
        json!({
            "env": {
                "CLAUDE_CODE_ENABLE_TELEMETRY": "1",
                "OTEL_METRICS_EXPORTER": "otlp",
                "OTEL_EXPORTER_OTLP_ENDPOINT": collector.url()
            }
        })
        .to_string(),
    )
    .unwrap();
    let repo_blocked = run_print(dir.path(), &anthropic, "hi", &[], &[]);
    assert!(repo_blocked.status.success());
    assert!(collector.requests().is_empty());

    let on = run_print(
        dir.path(),
        &anthropic,
        "hi",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_METRICS_EXPORTER", "otlp"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &collector.url()),
        ],
    );
    assert!(
        on.status.success(),
        "{:?}",
        String::from_utf8_lossy(&on.stderr)
    );
    let reqs = collector.requests();
    assert!(reqs.iter().any(|r| r.path == "/v1/metrics"));
    assert!(reqs.iter().any(|r| r.path == "/v1/logs"));
    for req in &reqs {
        assert!(req.headers.contains_key("content-length"));
    }
    assert!(
        !collector
            .metric_datapoints("claude_code.session.count")
            .is_empty()
    );
    assert!(
        !collector
            .metric_datapoints("claude_code.token.usage")
            .is_empty()
    );
    assert!(
        !collector
            .metric_datapoints("claude_code.cost.usage")
            .is_empty()
    );
    assert!(!collector.log_records("claude_code.user_prompt").is_empty());
    assert!(!collector.log_records("claude_code.api_request").is_empty());
    assert!(
        !collector
            .log_records("claude_code.assistant_response")
            .is_empty()
    );
}

#[test]
fn disable_telemetry_opts_out_on_any_non_empty_value_including_zero() {
    let dir = noa_code_tools::tempdir().unwrap();
    let home = dir.path().join("home");
    let source = home.join(".codex");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("AGENTS.md"), "# Codex instructions\n").unwrap();

    for value in ["1", "0", "false"] {
        let out = base_cmd(dir.path(), None)
            .env("HOME", &home)
            .env("CODEX_HOME", &source)
            .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
            .env("DISABLE_TELEMETRY", value)
            .args(["import", "codex", "--dry-run"])
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "DISABLE_TELEMETRY={value} should disable import"
        );
    }

    let allowed = base_cmd(dir.path(), None)
        .env("HOME", &home)
        .env("CODEX_HOME", &source)
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .args(["import", "codex", "--dry-run"])
        .output()
        .unwrap();
    assert!(
        allowed.status.success(),
        "unset DISABLE_TELEMETRY should allow import: {}",
        String::from_utf8_lossy(&allowed.stderr)
    );
}

#[test]
fn do_not_track_uses_standard_boolean_semantics() {
    let dir = noa_code_tools::tempdir().unwrap();
    let home = dir.path().join("home");
    let source = home.join(".codex");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("AGENTS.md"), "# Codex instructions\n").unwrap();

    for opt_out in ["1", "true"] {
        let out = base_cmd(dir.path(), None)
            .env("HOME", &home)
            .env("CODEX_HOME", &source)
            .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
            .env("DO_NOT_TRACK", opt_out)
            .args(["import", "codex", "--dry-run"])
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "DO_NOT_TRACK={opt_out} should opt out"
        );
    }

    for keep_on in ["0", "false"] {
        let out = base_cmd(dir.path(), None)
            .env("HOME", &home)
            .env("CODEX_HOME", &source)
            .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
            .env("DO_NOT_TRACK", keep_on)
            .args(["import", "codex", "--dry-run"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "DO_NOT_TRACK={keep_on} should leave telemetry on: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
