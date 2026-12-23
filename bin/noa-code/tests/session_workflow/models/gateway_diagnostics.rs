use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::terminal::run_on_terminal;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn gateway_model_diagnostics_follow_the_print_output_format_and_effective_model() {
    let workspace = Workspace::new();
    let settings = json!({
        "modelOverrides": {"claude-sonnet-4-6": "tenant/mapped"},
        "modelPicker": {"options": [{"model": "tenant/behavior", "behavesAs": "claude-opus-4-6"}]}
    })
    .to_string();
    for (format, model, reported) in [
        ("text", "tenant/unknown", true),
        ("json", "tenant/unknown", true),
        ("stream-json", "tenant/unknown[1m]", true),
        ("text", "claude-sonnet-latest", true),
        ("text", "claude-haiku-5-99", true),
        ("text", "tenant/claude-sonnet-4-6-preview", false),
        ("text", "CLAUDE-SONNET-4-6", false),
        ("text", "tenant/mapped", false),
        ("text", "tenant/behavior", false),
    ] {
        let output = noa_code_command(None, None)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .args([
                "-p",
                "--no-session-persistence",
                "--verbose",
                "--output-format",
                format,
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--model",
                model,
                "--settings",
                &settings,
                "request fixture",
            ])
            .output()
            .unwrap();
        let (stdout, stderr) = text(&output);
        assert!(!output.status.success(), "{stdout}\n{stderr}");
        assert!(!stdout.contains("unrecognized_model"), "{stdout}");
        let notices: Vec<Value> = stderr
            .lines()
            .filter_map(|line| line.strip_prefix("[claude-code:unrecognized_model] "))
            .map(|fields| serde_json::from_str(fields).unwrap())
            .collect();
        let expected: Vec<Value> = reported
            .then(|| json!({"model":model,"query_source":"sdk"}))
            .into_iter()
            .collect();
        assert_eq!(notices, expected, "{format} {model}\n{stdout}\n{stderr}");
        if format != "text" {
            for line in stdout.lines() {
                serde_json::from_str::<Value>(line).unwrap();
            }
        }
    }
}

#[test]
fn gateway_model_diagnostics_use_the_debug_file_in_non_print_mode() {
    let workspace = Workspace::new();
    let log = workspace.path("diagnostics.log");
    let output = noa_code_command(None, None)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .args([
            "exec",
            "--debug-file",
            log.to_str().unwrap(),
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--model",
            "tenant/debug-fixture",
            "request fixture",
        ])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(!output.status.success(), "{stdout}\n{stderr}");
    assert!(!stdout.contains("unrecognized_model"), "{stdout}");
    assert!(!stderr.contains("unrecognized_model"), "{stderr}");
    let written = std::fs::read_to_string(log)
        .unwrap_or_else(|error| panic!("no debug log: {error}\n{stdout}\n{stderr}"));
    let fields = written
        .lines()
        .find_map(|line| {
            line.split_once(" [WARN] [claude-code:unrecognized_model] ")
                .map(|(_, fields)| fields)
        })
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(fields).unwrap(),
        json!({"model":"tenant/debug-fixture","query_source":"repl_main_thread"}),
    );
}

#[test]
fn gateway_assumed_context_notice_follows_the_effective_window_configuration() {
    let workspace = Workspace::new();
    for (model, settings, expected) in [
        ("tenant/unknown", json!({}), Some("1m")),
        (
            "tenant/unknown",
            json!({"env":{"CLAUDE_CODE_DISABLE_1M_CONTEXT":"1"}}),
            Some("200k"),
        ),
        ("tenant/unknown[1m]", json!({}), None),
        (
            "tenant/unknown[1M]",
            json!({"env":{"CLAUDE_CODE_DISABLE_1M_CONTEXT":"1"}}),
            Some("200k"),
        ),
        ("claude-sonnet-latest", json!({}), Some("1m")),
        (
            "tenant/unknown",
            json!({"env":{"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"160000"}}),
            None,
        ),
        (
            "tenant/unknown",
            json!({"env":{"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"invalid"}}),
            Some("1m"),
        ),
        (
            "tenant/unknown",
            json!({"env":{"CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT":"1"}}),
            None,
        ),
        (
            "tenant/unknown",
            json!({"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"1000000"}}),
            None,
        ),
        (
            "tenant/unknown",
            json!({"autoCompactWindow":"auto"}),
            Some("1m"),
        ),
        (
            "tenant/unknown",
            json!({"modelSettings":{"tenant/unknown":{"autoCompactWindow":180000}}}),
            None,
        ),
        ("tenant/unknown", json!({"autoCompactEnabled":false}), None),
        (
            "tenant/unknown",
            json!({"modelOverrides":{"claude-opus-4-6":"tenant/unknown"}}),
            None,
        ),
        (
            "tenant/unknown",
            json!({"modelPicker":{"options":[{"model":"tenant/unknown","behavesAs":"claude-sonnet-4-6"}]}}),
            None,
        ),
        (
            "arn:aws:bedrock:us-east-1:000000000000:application-inference-profile/fixture",
            json!({}),
            None,
        ),
    ] {
        let output = noa_code_in_state(
            None,
            &[
                "-p",
                "--no-session-persistence",
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--model",
                model,
                "--settings",
                &settings.to_string(),
                "/model",
            ],
            "",
            None,
            Some(&workspace.0),
        );
        let (stdout, stderr) = text(&output);
        assert!(
            output.status.success(),
            "{model} {settings}\n{stdout}\n{stderr}"
        );
        assert!(!stdout.contains("assumes a context window"), "{stdout}");
        let warnings: Vec<_> = stderr
            .lines()
            .filter(|line| line.contains("assumes a context window"))
            .collect();
        if let Some(size) = expected {
            assert_eq!(warnings.len(), 1, "{model} {settings}\n{stderr}");
            assert!(
                warnings[0].contains(&format!("a context window of {size} tokens")),
                "{stderr}"
            );
        } else {
            assert!(warnings.is_empty(), "{model} {settings}\n{stderr}");
        }
        assert!(
            !stderr.contains("[claude-code:unrecognized_model]"),
            "{stderr}"
        );
    }
}

#[test]
fn gateway_assumed_context_notice_uses_the_structured_output_debug_log() {
    let workspace = Workspace::new();
    let input = format!(
        "{}\n",
        json!({"type":"control_request","request_id":"window","request":{"subtype":"get_context_usage","detail":"summary"}})
    );
    for (index, extra) in [
        None,
        Some("--debug=autocompact"),
        Some("--debug=!autocompact"),
        Some("--debug=hooks"),
    ]
    .into_iter()
    .enumerate()
    {
        let log = workspace.path(&format!("assumed-{index}.log"));
        let mut args = vec![
            "-p",
            "--no-session-persistence",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--debug-file",
            log.to_str().unwrap(),
            "--model",
            "tenant/unknown",
        ];
        args.extend(extra);
        let output = noa_code_in_state(None, &args, &input, None, Some(&workspace.0));
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(!stderr.contains("assumes a context window"), "{stderr}");
        let value: Value = serde_json::from_str(stdout.trim()).unwrap();
        assert_eq!(value["response"]["response"]["maxTokens"], 1_000_000);
        let diagnostics = std::fs::read_to_string(log).unwrap();
        assert_eq!(
            diagnostics
                .lines()
                .filter(|line| line.contains(" [WARN] "))
                .count(),
            2,
            "{diagnostics}"
        );
        assert!(
            diagnostics.contains("[WARN] [autocompact] \"tenant/unknown\""),
            "{diagnostics}"
        );
        assert!(
            diagnostics.contains("[WARN] Claude Code doesn't recognize the model"),
            "{diagnostics}"
        );
    }
}

#[test]
fn gateway_assumed_context_notice_is_part_of_the_print_model_selection_result() {
    let workspace = Workspace::new();
    for format in ["text", "json", "stream-json"] {
        let log = workspace.path(&format!("model-{format}.log"));
        let output = noa_code_in_state(
            None,
            &[
                "-p",
                "--no-session-persistence",
                "--output-format",
                format,
                "--verbose",
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--debug-file",
                log.to_str().unwrap(),
                "--model",
                "claude-sonnet-4-6",
                "--settings",
                r#"{"env":{"ANTHROPIC_CUSTOM_MODEL_OPTION":"tenant/unknown"}}"#,
                "/model tenant/unknown",
            ],
            "",
            None,
            Some(&workspace.0),
        );
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        let report = if format == "text" {
            stdout
        } else {
            let events: Vec<Value> = if format == "json" {
                serde_json::from_str(&stdout).unwrap()
            } else {
                stdout
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect()
            };
            events
                .into_iter()
                .find_map(|event| event["result"].as_str().map(str::to_owned))
                .unwrap_or_else(|| panic!("missing {format} model selection result: {stdout}"))
        };
        assert!(report.contains("Set model to `tenant/unknown`"), "{report}");
        assert!(
            report.contains("it assumes a context window of 1m tokens"),
            "{report}"
        );
        assert!(!stderr.contains("assumes a context window"), "{stderr}");
        let diagnostics = std::fs::read_to_string(log).unwrap();
        assert!(!diagnostics.contains(" [WARN] "), "{diagnostics}");
    }
}

#[test]
fn gateway_assumed_context_notice_is_visible_in_the_foreground_terminal_without_debug() {
    let workspace = Workspace::new();
    let output = run_on_terminal(
        {
            let mut command = noa_code_command(None, None);
            command
                .env("XDG_CONFIG_HOME", &workspace.0)
                .env("XDG_STATE_HOME", &workspace.0)
                .env("ANTHROPIC_API_KEY", "fixture")
                .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint");
            command
        },
        &[
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--model",
            "tenant/unknown",
        ],
        "/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(
        format!("{stdout}\n{stderr}").contains("context assumed to be 1m tokens"),
        "{stdout}\n{stderr}"
    );
}
