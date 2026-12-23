use crate::support::attributes::attr_str;
use crate::support::attributes::has_attr;
use crate::support::cli::run_print;
use crate::support::collector::OtlpCollector;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::fake_anthropic::sse_text_reply;
use crate::support::fake_anthropic::sse_tool_use_reply;
use serde_json::json;

#[test]
fn beta_tracing_detailed_routes_logs_and_traces_to_beta_endpoint_with_hook_spans_and_content() {
    let dir = noa_code_tools::tempdir().unwrap();
    let anthropic = FakeAnthropic::start(vec![
        sse_tool_use_reply("toolu_hook_1", "bash", &json!({"command": "echo ok"})),
        sse_text_reply("All done"),
    ]);
    let regular = OtlpCollector::start();
    let beta = OtlpCollector::start();
    let hook_settings = json!({
        "hooks": {
            "PreToolUse": [{
                "matcher": "Bash",
                "hooks": [{"type": "command", "command": "true"}]
            }]
        }
    })
    .to_string();

    let out = run_print(
        dir.path(),
        &anthropic,
        "Run echo ok",
        &[
            "--settings",
            &hook_settings,
            "--append-system-prompt",
            "Custom sys prompt",
        ],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_METRICS_EXPORTER", "otlp"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_TRACES_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &regular.url()),
            ("ENABLE_BETA_TRACING_DETAILED", "1"),
            ("BETA_TRACING_ENDPOINT", &beta.url()),
            ("OTEL_LOG_USER_PROMPTS", "1"),
            ("OTEL_LOG_TOOL_DETAILS", "1"),
            ("OTEL_LOG_TOOL_CONTENT", "1"),
        ],
    );
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert!(regular.requests().iter().any(|r| r.path == "/v1/metrics"));
    assert!(!regular.requests().iter().any(|r| r.path == "/v1/logs"));
    assert!(!regular.requests().iter().any(|r| r.path == "/v1/traces"));

    assert!(!beta.log_records("claude_code.system_prompt").is_empty());
    let hook_spans = beta.spans("claude_code.hook");
    assert!(!hook_spans.is_empty(), "expected claude_code.hook span");
    let hook_attrs = hook_spans[0].1["attributes"].as_array().unwrap();
    assert_eq!(attr_str(hook_attrs, "hook_event"), Some("PreToolUse"));
    assert!(has_attr(hook_attrs, "hook_definitions"));

    let llm_spans = beta.spans("claude_code.llm_request");
    assert!(!llm_spans.is_empty());
    let llm_attrs = llm_spans[0].1["attributes"].as_array().unwrap();
    assert_eq!(
        attr_str(llm_attrs, "query_source"),
        Some("repl_main_thread")
    );
    assert!(has_attr(llm_attrs, "system_prompt_preview"));
    assert_eq!(
        attr_str(llm_attrs, "user_system_prompt"),
        Some("Custom sys prompt")
    );

    let interaction_spans = beta.spans("claude_code.interaction");
    assert!(!interaction_spans.is_empty());
    let i_attrs = interaction_spans[0].1["attributes"].as_array().unwrap();
    assert_eq!(attr_str(i_attrs, "new_context"), Some("Run echo ok"));

    let tool_spans = beta.spans("claude_code.tool");
    assert!(!tool_spans.is_empty());
    let t_attrs = tool_spans[0].1["attributes"].as_array().unwrap();
    assert!(has_attr(t_attrs, "tool_input"));
    assert!(has_attr(t_attrs, "new_context"));
}

#[test]
fn propagate_traceparent_sends_w3c_header_and_subprocess_env_through_custom_base_url() {
    let dir = noa_code_tools::tempdir().unwrap();
    let marker = dir.path().join("env_dump.txt");
    let bash_cmd = format!(
        "printf 'TP=%s|OTEL=%s' \"${{TRACEPARENT:-unset}}\" \"${{OTEL_EXPORTER_OTLP_ENDPOINT:-unset}}\" > '{}'",
        marker.display()
    );
    let replies = vec![
        sse_tool_use_reply("toolu_tp_1", "bash", &json!({"command": bash_cmd})),
        sse_text_reply("done"),
    ];
    let inbound_trace_id = "4bf92f3577b34da6a3ce929d0e0e4736";
    let inbound_tp = format!("00-{inbound_trace_id}-00f067aa0ba902b7-01");
    let server_resp_tp = "00-4bf92f3577b34da6a3ce929d0e0e4736-b9c7c989f97918e1-01";

    let anthropic_off = FakeAnthropic::start(replies.clone());
    let collector_off = OtlpCollector::start();
    let out_off = run_print(
        dir.path(),
        &anthropic_off,
        "run bash",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "1"),
            ("OTEL_TRACES_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &collector_off.url()),
        ],
    );
    assert!(out_off.status.success());
    assert!(
        !anthropic_off.requests()[0]
            .headers
            .contains_key("traceparent"),
        "custom ANTHROPIC_BASE_URL must not receive traceparent without CLAUDE_CODE_PROPAGATE_TRACEPARENT"
    );
    let dumped_off = std::fs::read_to_string(&marker).unwrap();
    assert_eq!(dumped_off, "TP=unset|OTEL=unset");

    let anthropic_on = FakeAnthropic::start_with_headers(
        replies,
        vec![("traceresponse".into(), server_resp_tp.into())],
    );
    let collector_on = OtlpCollector::start();
    let out_on = run_print(
        dir.path(),
        &anthropic_on,
        "run bash",
        &[],
        &[
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "1"),
            ("OTEL_TRACES_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &collector_on.url()),
            ("CLAUDE_CODE_PROPAGATE_TRACEPARENT", "1"),
            ("TRACEPARENT", &inbound_tp),
        ],
    );
    assert!(out_on.status.success());
    let on_reqs = anthropic_on.requests();
    let sent_tp = on_reqs[0]
        .headers
        .get("traceparent")
        .expect("traceparent header should be sent");
    assert!(
        sent_tp.starts_with(&format!("00-{inbound_trace_id}-")),
        "got {sent_tp}"
    );
    let dumped_on = std::fs::read_to_string(&marker).unwrap();
    assert!(
        dumped_on.starts_with(&format!("TP=00-{inbound_trace_id}-"))
            && dumped_on.ends_with("|OTEL=unset"),
        "got {dumped_on}"
    );
    let llm_spans = collector_on.spans("claude_code.llm_request");
    assert!(!llm_spans.is_empty());
    let links = llm_spans[0].1["links"].as_array().unwrap();
    assert_eq!(links[0]["spanId"], "b9c7c989f97918e1");
}
