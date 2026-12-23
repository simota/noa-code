use crate::support::attributes::attr_int;
use crate::support::attributes::attr_str;
use crate::support::attributes::has_attr;
use crate::support::cli::run_print;
use crate::support::collector::OtlpCollector;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::fake_anthropic::sse_text_reply;
use serde_json::json;
use std::process::Command;

#[test]
fn otel_metrics_cardinality_and_resource_include_flags() {
    let dir = noa_code_tools::tempdir().unwrap();
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(init.success());
    let remote = Command::new("git")
        .args([
            "remote",
            "add",
            "origin",
            "git@github.com:Example-Org/Telemetry-Repo.git",
        ])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(remote.success());

    let anthropic = FakeAnthropic::start(vec![sse_text_reply("ok")]);

    let col_defaults = OtlpCollector::start();
    let out_def = run_print(
        dir.path(),
        &anthropic,
        "hi",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_METRICS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &col_defaults.url()),
            ("CLAUDE_CODE_ACCOUNT_UUID", "acct-uuid-123"),
            ("CLAUDE_CODE_ENTRYPOINT", "sdk-py"),
            (
                "OTEL_RESOURCE_ATTRIBUTES",
                "department=engineering,team.id=core",
            ),
        ],
    );
    assert!(out_def.status.success());
    let dps_def = col_defaults.metric_datapoints("claude_code.session.count");
    let (res_def, dp_def) = &dps_def[0];
    assert!(has_attr(dp_def, "session.id"));
    assert_eq!(attr_str(dp_def, "user.account_uuid"), Some("acct-uuid-123"));
    assert!(!has_attr(dp_def, "app.version"));
    assert!(!has_attr(dp_def, "app.entrypoint"));
    assert!(!has_attr(dp_def, "vcs.repository.url.full"));
    assert_eq!(attr_str(dp_def, "department"), Some("engineering"));
    assert_eq!(attr_str(res_def, "department"), Some("engineering"));
    assert!(!has_attr(res_def, "host.name"));
    assert!(!has_attr(res_def, "host.id"));

    let col_toggled = OtlpCollector::start();
    let out_tog = run_print(
        dir.path(),
        &anthropic,
        "hi",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_METRICS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &col_toggled.url()),
            ("CLAUDE_CODE_ACCOUNT_UUID", "acct-uuid-123"),
            ("CLAUDE_CODE_ENTRYPOINT", "sdk-py"),
            (
                "OTEL_RESOURCE_ATTRIBUTES",
                "department=engineering,team.id=core",
            ),
            ("OTEL_METRICS_INCLUDE_SESSION_ID", "false"),
            ("OTEL_METRICS_INCLUDE_ACCOUNT_UUID", "false"),
            ("OTEL_METRICS_INCLUDE_VERSION", "true"),
            ("OTEL_METRICS_INCLUDE_ENTRYPOINT", "true"),
            ("OTEL_METRICS_INCLUDE_RESOURCE_ATTRIBUTES", "false"),
            ("OTEL_METRICS_INCLUDE_REPOSITORY", "true"),
            ("OTEL_RESOURCE_INCLUDE_HOST", "1"),
        ],
    );
    assert!(out_tog.status.success());
    let dps_tog = col_toggled.metric_datapoints("claude_code.session.count");
    let (res_tog, dp_tog) = &dps_tog[0];
    assert!(!has_attr(dp_tog, "session.id"));
    assert!(!has_attr(dp_tog, "user.account_uuid"));
    assert_eq!(
        attr_str(dp_tog, "app.version"),
        Some(env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(attr_str(dp_tog, "app.entrypoint"), Some("sdk-py"));
    assert!(!has_attr(dp_tog, "department"));
    assert_eq!(attr_str(res_tog, "department"), Some("engineering"));
    assert_eq!(
        attr_str(dp_tog, "vcs.repository.url.full"),
        Some("https://github.com/example-org/telemetry-repo")
    );
    assert_eq!(attr_str(dp_tog, "vcs.owner.name"), Some("example-org"));
    assert_eq!(
        attr_str(dp_tog, "vcs.repository.name"),
        Some("telemetry-repo")
    );
    assert_eq!(attr_str(dp_tog, "vcs.provider.name"), Some("github"));
    assert!(has_attr(res_tog, "host.name"));
    assert!(!has_attr(dp_tog, "host.name"));
    assert!(!has_attr(dp_tog, "host.id"));
    assert_eq!(
        attr_int(&[json!({"key":"k","value":{"intValue":"7"}})], "k"),
        Some(7)
    );
}
