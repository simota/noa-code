use crate::support::attributes::attr_bool;
use crate::support::attributes::attr_str;
use crate::support::attributes::has_attr;
use crate::support::cli::run_print;
use crate::support::collector::OtlpCollector;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::fake_anthropic::sse_text_reply;
use crate::support::fake_anthropic::sse_thinking_and_text_reply;
use crate::support::fake_anthropic::sse_tool_use_reply;
use serde_json::{Value, json};

#[test]
fn otel_log_user_prompts_and_assistant_responses_gating_and_fallback() {
    let dir = noa_code_tools::tempdir().unwrap();
    let anthropic = FakeAnthropic::start(vec![sse_text_reply("Secret assistant reply")]);

    let col_default = OtlpCollector::start();
    let out = run_print(
        dir.path(),
        &anthropic,
        "Secret user prompt",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_TRACES_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &col_default.url()),
        ],
    );
    assert!(out.status.success());
    let up_def = col_default.log_records("claude_code.user_prompt");
    let up_def_attrs = up_def[0].1["attributes"].as_array().unwrap();
    assert!(!has_attr(up_def_attrs, "prompt"));
    assert!(!has_attr(up_def_attrs, "prompt_text"));
    let ar_def = col_default.log_records("claude_code.assistant_response");
    assert_eq!(
        attr_str(ar_def[0].1["attributes"].as_array().unwrap(), "response"),
        Some("<REDACTED>")
    );
    let span_def = col_default.spans("claude_code.interaction");
    assert_eq!(
        attr_str(
            span_def[0].1["attributes"].as_array().unwrap(),
            "user_prompt"
        ),
        Some("<REDACTED>")
    );

    let col_fallback = OtlpCollector::start();
    let out = run_print(
        dir.path(),
        &anthropic,
        "Secret user prompt",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &col_fallback.url()),
            ("OTEL_LOG_USER_PROMPTS", "1"),
        ],
    );
    assert!(out.status.success());
    let up_fb = col_fallback.log_records("claude_code.user_prompt");
    let up_fb_attrs = up_fb[0].1["attributes"].as_array().unwrap();
    assert_eq!(attr_str(up_fb_attrs, "prompt"), Some("Secret user prompt"));
    assert_eq!(
        attr_str(up_fb_attrs, "prompt_text"),
        Some("Secret user prompt")
    );
    let ar_fb = col_fallback.log_records("claude_code.assistant_response");
    assert_eq!(
        attr_str(ar_fb[0].1["attributes"].as_array().unwrap(), "response"),
        Some("Secret assistant reply")
    );

    let col_explicit_zero = OtlpCollector::start();
    let out = run_print(
        dir.path(),
        &anthropic,
        "Secret user prompt",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &col_explicit_zero.url()),
            ("OTEL_LOG_USER_PROMPTS", "1"),
            ("OTEL_LOG_ASSISTANT_RESPONSES", "0"),
        ],
    );
    assert!(out.status.success());
    let ar_zero = col_explicit_zero.log_records("claude_code.assistant_response");
    assert_eq!(
        attr_str(ar_zero[0].1["attributes"].as_array().unwrap(), "response"),
        Some("<REDACTED>")
    );

    let col_explicit_one = OtlpCollector::start();
    let out = run_print(
        dir.path(),
        &anthropic,
        "Secret user prompt",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &col_explicit_one.url()),
            ("OTEL_LOG_ASSISTANT_RESPONSES", "1"),
        ],
    );
    assert!(out.status.success());
    let up_one = col_explicit_one.log_records("claude_code.user_prompt");
    assert!(!has_attr(
        up_one[0].1["attributes"].as_array().unwrap(),
        "prompt"
    ));
    let ar_one = col_explicit_one.log_records("claude_code.assistant_response");
    assert_eq!(
        attr_str(ar_one[0].1["attributes"].as_array().unwrap(), "response"),
        Some("Secret assistant reply")
    );
}

#[test]
fn otel_log_managed_settings_emits_redacted_settings_and_sha256_digest() {
    let dir = noa_code_tools::tempdir().unwrap();
    let anthropic = FakeAnthropic::start(vec![sse_text_reply("ok")]);
    let parent_policy = json!({
        "allowManagedPermissionRulesOnly": true,
        "permissions": {"deny": ["Read(/etc/secret)"]}
    })
    .to_string();

    let col_off = OtlpCollector::start();
    let out_off = run_print(
        dir.path(),
        &anthropic,
        "hi",
        &["--managed-settings", &parent_policy],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &col_off.url()),
        ],
    );
    assert!(out_off.status.success());
    let ev_off = col_off.log_records("claude_code.managed_settings_resolved");
    assert!(!ev_off.is_empty());
    let attrs_off = ev_off[0].1["attributes"].as_array().unwrap();
    assert_eq!(
        attr_str(attrs_off, "managed_settings.trigger"),
        Some("startup")
    );
    assert!(!has_attr(attrs_off, "managed_settings.settings"));
    assert!(!has_attr(attrs_off, "managed_settings.resolved_sha256"));

    let col_on = OtlpCollector::start();
    let out_on = run_print(
        dir.path(),
        &anthropic,
        "hi",
        &["--managed-settings", &parent_policy],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &col_on.url()),
            ("OTEL_LOG_MANAGED_SETTINGS", "1"),
        ],
    );
    assert!(out_on.status.success());
    let ev_on = col_on.log_records("claude_code.managed_settings_resolved");
    assert!(!ev_on.is_empty());
    let attrs_on = ev_on[0].1["attributes"].as_array().unwrap();
    let sha = attr_str(attrs_on, "managed_settings.resolved_sha256").unwrap();
    assert_eq!(sha.len(), 64);
    let settings_json = attr_str(attrs_on, "managed_settings.settings").unwrap();
    assert!(
        settings_json.contains("Read([REDACTED])"),
        "got {settings_json}"
    );
    assert!(!settings_json.contains("/etc/secret"));
    assert_eq!(
        attr_bool(attrs_on, "managed_settings.settings_truncated"),
        Some(false)
    );
}

#[test]
fn otel_log_raw_api_bodies_inline_and_file_modes() {
    let dir = noa_code_tools::tempdir().unwrap();
    let anthropic = FakeAnthropic::start(vec![sse_thinking_and_text_reply(
        "private reasoning chain",
        "public answer",
    )]);

    let col_inline = OtlpCollector::start();
    let out_inline = run_print(
        dir.path(),
        &anthropic,
        "hello raw",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &col_inline.url()),
            ("OTEL_LOG_RAW_API_BODIES", "1"),
        ],
    );
    assert!(out_inline.status.success());
    let req_ev = col_inline.log_records("claude_code.api_request_body");
    let resp_ev = col_inline.log_records("claude_code.api_response_body");
    assert!(!req_ev.is_empty());
    assert!(!resp_ev.is_empty());
    let req_attrs = req_ev[0].1["attributes"].as_array().unwrap();
    let resp_attrs = resp_ev[0].1["attributes"].as_array().unwrap();
    assert_eq!(
        attr_str(req_attrs, "request_body_id"),
        attr_str(resp_attrs, "request_body_id")
    );
    let resp_body = attr_str(resp_attrs, "body").unwrap();
    assert!(resp_body.contains("public answer"));
    assert!(resp_body.contains("[REDACTED]"));
    assert!(!resp_body.contains("private reasoning chain"));

    let bodies_dir = dir.path().join("raw-bodies");
    let file_mode = format!("file:{}", bodies_dir.display());
    let col_file = OtlpCollector::start();
    let out_file = run_print(
        dir.path(),
        &anthropic,
        "hello file mode",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &col_file.url()),
            ("OTEL_LOG_RAW_API_BODIES", &file_mode),
        ],
    );
    assert!(out_file.status.success());
    let req_ev_f = col_file.log_records("claude_code.api_request_body");
    let resp_ev_f = col_file.log_records("claude_code.api_response_body");
    let req_ref = attr_str(req_ev_f[0].1["attributes"].as_array().unwrap(), "body_ref").unwrap();
    let resp_ref = attr_str(resp_ev_f[0].1["attributes"].as_array().unwrap(), "body_ref").unwrap();
    assert!(!has_attr(
        req_ev_f[0].1["attributes"].as_array().unwrap(),
        "body"
    ));
    assert!(
        std::fs::read_to_string(req_ref)
            .unwrap()
            .contains("hello file mode")
    );
    let saved_resp = std::fs::read_to_string(resp_ref).unwrap();
    assert!(saved_resp.contains("public answer"));
    assert!(!saved_resp.contains("private reasoning chain"));
    let index = std::fs::read_to_string(bodies_dir.join("index.jsonl")).unwrap();
    let line: Value = serde_json::from_str(index.lines().next().unwrap()).unwrap();
    assert_eq!(line["model"], "claude-sonnet-4-5");
    assert!(line["request_file"].as_str().is_some());
    assert!(line["response_file"].as_str().is_some());
}

#[test]
fn otel_log_tool_content_and_tool_details_gate_span_events_and_attributes() {
    let dir = noa_code_tools::tempdir().unwrap();
    let sample_file = dir.path().join("sample.txt");
    std::fs::write(&sample_file, "file-secret-content-123\n").unwrap();
    let replies = vec![
        sse_tool_use_reply("toolu_read_1", "read", &json!({"path": sample_file})),
        sse_tool_use_reply(
            "toolu_bash_ok",
            "bash",
            &json!({"command": "echo bash-secret-456"}),
        ),
        sse_tool_use_reply(
            "toolu_bash_err",
            "bash",
            &json!({"command": "echo boom-detail >&2; exit 2"}),
        ),
        sse_text_reply("finished"),
    ];

    let anthropic_off = FakeAnthropic::start(replies.clone());
    let col_off = OtlpCollector::start();
    let out_off = run_print(
        dir.path(),
        &anthropic_off,
        "run tools",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_TRACES_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &col_off.url()),
        ],
    );
    assert!(out_off.status.success());
    for (_, rec) in col_off.log_records("claude_code.tool_result") {
        let attrs = rec["attributes"].as_array().unwrap();
        assert!(!has_attr(attrs, "tool_parameters"));
        assert!(!has_attr(attrs, "tool_input"));
        assert!(!has_attr(attrs, "error"));
    }
    for (_, span) in col_off.spans("claude_code.tool") {
        assert!(span.get("events").is_none());
    }

    let anthropic_on = FakeAnthropic::start(replies);
    let col_on = OtlpCollector::start();
    let out_on = run_print(
        dir.path(),
        &anthropic_on,
        "run tools",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "1"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_TRACES_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &col_on.url()),
            ("OTEL_LOG_TOOL_DETAILS", "1"),
            ("OTEL_LOG_TOOL_CONTENT", "1"),
        ],
    );
    assert!(out_on.status.success());
    let tool_results = col_on.log_records("claude_code.tool_result");
    assert!(tool_results.len() >= 3);
    let bash_err = tool_results
        .iter()
        .find(|(_, rec)| {
            attr_str(rec["attributes"].as_array().unwrap(), "tool_use_id") == Some("toolu_bash_err")
        })
        .unwrap();
    let err_attrs = bash_err.1["attributes"].as_array().unwrap();
    assert!(has_attr(err_attrs, "tool_parameters"));
    assert!(has_attr(err_attrs, "tool_input"));
    assert!(
        attr_str(err_attrs, "error")
            .unwrap()
            .contains("boom-detail")
    );

    let tool_spans = col_on.spans("claude_code.tool");
    let read_span = tool_spans
        .iter()
        .find(|(_, s)| {
            attr_str(s["attributes"].as_array().unwrap(), "tool_use_id") == Some("toolu_read_1")
        })
        .unwrap();
    let read_events = read_span.1["events"].as_array().unwrap();
    assert_eq!(read_events[0]["name"], "tool.output");
    let ev_attrs = read_events[0]["attributes"].as_array().unwrap();
    assert!(
        attr_str(ev_attrs, "content")
            .unwrap()
            .contains("file-secret-content-123")
    );
    assert!(has_attr(ev_attrs, "file_path"));

    let bash_span = tool_spans
        .iter()
        .find(|(_, s)| {
            attr_str(s["attributes"].as_array().unwrap(), "tool_use_id") == Some("toolu_bash_ok")
        })
        .unwrap();
    let bash_events = bash_span.1["events"].as_array().unwrap();
    assert_eq!(bash_events[0]["name"], "tool.output");
    let bash_ev_attrs = bash_events[0]["attributes"].as_array().unwrap();
    assert!(
        attr_str(bash_ev_attrs, "output")
            .unwrap()
            .contains("bash-secret-456")
    );
    assert_eq!(
        attr_str(bash_ev_attrs, "bash_command"),
        Some("echo bash-secret-456")
    );
}
