use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;

#[test]
fn print_usage_reports_uncapped_gateway_spend_in_text_and_json() {
    let workspace = Workspace::new();
    let usage = json!({
        "limits": [],
        "extra_usage": {
            "currency":"USD", "monthly_limit":null, "used_credits":27206,
            "daily":{"limit":null,"used_credits":1306},
            "weekly":{"limit":null,"used_credits":8076}
        }
    });
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{usage}"
    );
    let gateway = FakeAnthropic::serving(vec![response.clone(), response]);
    let run = |format| {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env_remove("ANTHROPIC_API_KEY")
            .env("ANTHROPIC_AUTH_TOKEN", "fixture-only")
            .env("ANTHROPIC_BASE_URL", &gateway.base)
            .args([
                "--bare",
                "--no-session-persistence",
                "-p",
                "--output-format",
                format,
                "/usage",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        output
    };
    let text_output = run("text");
    let plain = text(&text_output).0;
    let summary = "$13.06 today · $80.76 this week · $272.06 this month";
    assert!(plain.contains(summary), "{plain}");
    let json_output = run("json");
    let result: Value = serde_json::from_slice(&json_output.stdout).unwrap();
    assert_eq!(result["local_command"], "usage");
    assert!(result["result"].as_str().unwrap().contains(summary));
    assert_eq!(gateway.requests(), vec![Value::Null, Value::Null]);
}

#[test]
fn print_usage_aliases_read_saved_usage_without_a_model() {
    let workspace = Workspace::new();
    let path = workspace.path("usage.jsonl");
    let config = noa_code_agent::SessionConfig {
        cwd: workspace.0.clone(),
        provider: "anthropic".into(),
        model: "claude-sonnet-5-5".into(),
        effort: "high".into(),
        permissions: "workspace-write".into(),
        compaction: false,
        system: String::new(),
        agent: None,
    };
    drop(noa_code_agent::Session::create(&path, config).unwrap());
    let mut log = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(
        log,
        "{}",
        json!({
            "message":{"role":"user","blocks":[{"type":"text","text":"Test request."}]}
        })
    )
    .unwrap();
    writeln!(log, "{}", json!({
        "message":{"role":"assistant","blocks":[{"type":"text","text":"Test response."}]},
        "stop":"end_turn",
        "model_usage":{"input_tokens":700,"output_tokens":100,"cache_read_input_tokens":400,"cache_write_input_tokens":100},
        "request_metrics":{"model":"claude-sonnet-5-5","duration_ms":1300,"activity":{"id":"00000000000000000000000000000001","unix_seconds":100,"cache_inputs":{"scope":9,"tools":1,"system":1}}}
    })).unwrap();
    drop(log);
    let before = std::fs::read(&path).unwrap();
    for command in ["/usage", "/cost", "/stats"] {
        let output = noa_code(
            None,
            &[
                "-p",
                "--resume",
                path.to_str().unwrap(),
                "--output-format",
                "json",
                command,
            ],
            "",
        );
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["local_command"], &command[1..], "{}", text(&output).1);
        assert_eq!(reply["num_turns"], 0);
        let report = reply["result"].as_str().unwrap();
        assert!(report.contains("$0.0017"), "{report}");
        assert!(
            report.contains("200 input, 100 output, 400 cache read, 100 cache write"),
            "{report}"
        );
        assert!(report.contains("claude-sonnet-5-5"), "{report}");
        if command == "/usage" {
            assert!(
                report.contains("Prompt cache (main): 1 request · 57% of input tokens from cache"),
                "{report}"
            );
        }
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);

    let mut log = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    for record in [
        json!({"request_usage":{"model":"claude-sonnet-5-5","tokens":{"input_tokens":4000,"cache_read_input_tokens":3900,"output_tokens":100}}}),
        json!({"message":{"role":"user","blocks":[{"type":"text","text":"The tool definition has changed."}]}}),
        json!({"message":{"role":"assistant","blocks":[{"type":"text","text":"The new definition was used."}]},"stop":"end_turn","model_usage":{"input_tokens":750,"cache_read_input_tokens":100,"cache_write_input_tokens":500,"output_tokens":100},"request_metrics":{"model":"claude-sonnet-5-5","activity":{"id":"00000000000000000000000000000002","unix_seconds":110,"cache_inputs":{"scope":9,"tools":2,"system":1}}}}),
        json!({"context_compaction":{"after":4,"summary":"Prior requests summarized."}}),
        json!({"message":{"role":"user","blocks":[{"type":"text","text":"Continue."}]}}),
        json!({"message":{"role":"assistant","blocks":[{"type":"text","text":"After compaction."}]},"stop":"end_turn","model_usage":{"input_tokens":560,"cache_read_input_tokens":0,"cache_write_input_tokens":500,"output_tokens":100},"request_metrics":{"model":"claude-sonnet-5-5"}}),
    ] {
        writeln!(log, "{record}").unwrap();
    }
    drop(log);
    let output = noa_code(
        None,
        &["-p", "--resume", path.to_str().unwrap(), "/usage"],
        "",
    );
    let (report, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(report.contains("Recorded model replies: 4"), "{report}");
    assert!(
        report.contains("Prompt cache (main): 3 requests · 24% of input tokens from cache"),
        "{report}"
    );
    assert!(report.contains("1 miss · 1 expected rebuild"), "{report}");
    assert!(
        report.contains("Likely cause: tool definitions changed"),
        "{report}"
    );
}

#[test]
fn print_recap_with_no_history_is_a_local_result() {
    let workspace = Workspace::new();
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .args([
            "--bare",
            "--no-session-persistence",
            "-p",
            "--output-format",
            "json",
            "/recap",
        ])
        .output()
        .unwrap();
    let (_, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["local_command"], "recap");
    assert_eq!(result["result"], "No conversation to recap.");
    assert_eq!(result["num_turns"], 0);
}
