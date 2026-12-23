use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn gateway_context_limit_warning_stays_on_stderr_in_text_mode() {
    let workspace = Workspace::new();
    let output = noa_code_in_state(
        None,
        &[
            "-p",
            "--no-session-persistence",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--model",
            "tenant/window-fixture",
            "--settings",
            r#"{"env":{"CLAUDE_CODE_DISABLE_1M_CONTEXT":"1","CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT":"1"}}"#,
            "/model",
        ],
        "",
        None,
        Some(&workspace.0),
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(!stdout.contains("200K limit"), "{stdout}");
    let warnings: Vec<_> = stderr
        .lines()
        .filter(|line| line.contains("200K limit"))
        .collect();
    assert_eq!(
        warnings,
        [
            "CLAUDE_CODE_DISABLE_1M_CONTEXT is set, but the 200K limit isn't enforced for tenant/window-fixture, so this session can grow past it. To enforce it, set CLAUDE_CODE_AUTO_COMPACT_WINDOW=200000 (or the autoCompactWindow setting) or update to a Claude Code version that recognizes tenant/window-fixture."
        ]
    );
}

#[test]
fn sdk_context_limit_warning_uses_the_winning_window_and_respects_debug_filters() {
    let workspace = Workspace::new();
    let unknown = "tenant/window-fixture";
    let legacy = "tenant/claude-sonnet-4-5-preview";
    let request = format!(
        "{}\n",
        json!({"type":"control_request","request_id":"window","request":{"subtype":"get_context_usage","detail":"summary"}})
    );
    let opt_out = json!({"env":{"CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT":"1"}});
    let settings_cap = json!({
        "autoCompactWindow": 200000,
        "env": {"CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT":"1"}
    });
    for (index, (model, mut settings, extra, window, threshold, warning)) in [
        (unknown, opt_out.clone(), &["--debug=autocompact"][..], 200_000, Some(167_000), true),
        (unknown, opt_out.clone(), &["--debug=!autocompact"][..], 200_000, Some(167_000), false),
        (unknown, settings_cap.clone(), &[][..], 200_000, Some(167_000), false),
        (unknown, settings_cap, &["--autocompact", "auto"][..], 200_000, Some(167_000), true),
        (unknown, json!({"env":{"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"350000"}}), &["--autocompact","201000"][..], 201_000, Some(168_000), true),
        (unknown, json!({"env":{"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"350000","CLAUDE_CODE_AUTO_COMPACT_WINDOW":"250000","DISABLE_AUTO_COMPACT":"1"}}), &["--autocompact","199000"][..], 250_000, None, false),
        (legacy, json!({}), &["--betas","context-1m-2025-08-07"][..], 200_000, Some(167_000), true),
        (legacy, json!({"autoCompactWindow":200000}), &["--betas","context-1m-2025-08-07"][..], 200_000, Some(167_000), false),
        ("tenant/claude-sonnet-4-6-preview", opt_out, &[][..], 200_000, Some(167_000), false),
    ].into_iter().enumerate() {
        let log = workspace.path(&format!("debug-{index}.txt"));
        settings["env"]["CLAUDE_CODE_DISABLE_1M_CONTEXT"] = json!("1");
        let mut args = vec![
                "-p", "--no-session-persistence",
                "--input-format", "stream-json",
                "--output-format", "stream-json",
                "--verbose",
                "--cwd", workspace.0.to_str().unwrap(),
                "--debug-file", log.to_str().unwrap(),
                "--model", model,
        ];
        let settings = settings.to_string();
        args.extend(["--settings",&settings]);
        args.extend(extra);
        let output = noa_code_in_state(None, &args, &request, None, Some(&workspace.0));
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{model} {extra:?}\n{stdout}\n{stderr}");
        assert!(!stderr.contains("200K limit"), "{stderr}");
        let message: Value = serde_json::from_str(stdout.trim()).unwrap();
        let data = &message["response"]["response"];
        assert_eq!(data["maxTokens"], window, "{model} {extra:?}");
        assert_eq!(data["rawMaxTokens"], window, "{model} {extra:?}");
        assert_eq!(data["autoCompactThreshold"], json!(threshold), "{model} {extra:?}");
        if warning {
            let contents = std::fs::read_to_string(&log).unwrap();
            assert_eq!(contents.lines().filter(|line| line.contains(" [WARN] ")).count(), 1, "{contents}");
            assert!(contents.contains(" [WARN] [autocompact] CLAUDE_CODE_DISABLE_1M_CONTEXT"), "{contents}");
            assert_eq!(contents.contains(" or update to a Claude Code version"), model == unknown, "{contents}");
        } else {
            let contents = std::fs::read_to_string(&log).unwrap_or_default();
            assert!(!contents.contains(" [WARN] "), "{model} {extra:?}\n{contents}");
        }
    }
}

#[test]
fn sdk_gateway_context_limits_apply_to_the_effective_model_and_compaction_mode() {
    let workspace = Workspace::new();
    let request = format!(
        "{}\n",
        json!({"type":"control_request","request_id":"window","request":{"subtype":"get_context_usage","detail":"summary"}})
    );
    for (model, env, expected_model, limit, threshold) in [
        (
            "claude-sonnet-4-6",
            json!({"CLAUDE_AUTOCOMPACT_PCT_OVERRIDE":"40"}),
            "claude-sonnet-4-6",
            200_000,
            Some(167_000),
        ),
        (
            "claude-sonnet-4-6",
            json!({"CLAUDE_AUTOCOMPACT_PCT_OVERRIDE":"40","CLAUDE_CODE_MAX_OUTPUT_TOKENS":"900"}),
            "claude-sonnet-4-6",
            200_000,
            Some(186_100),
        ),
        (
            "claude-opus-5-5",
            json!({"CLAUDE_AUTOCOMPACT_PCT_OVERRIDE":"40"}),
            "claude-opus-5-5",
            1_000_000,
            Some(967_000),
        ),
        (
            "claude-3-5-sonnet-20241022",
            json!({"CLAUDE_AUTOCOMPACT_PCT_OVERRIDE":"40"}),
            "claude-3-5-sonnet-20241022",
            200_000,
            Some(178_808),
        ),
        (
            "tenant/studio",
            json!({}),
            "tenant/studio",
            1_000_000,
            Some(967_000),
        ),
        (
            "tenant/studio",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"250000"}),
            "tenant/studio",
            250_000,
            Some(217_000),
        ),
        (
            "tenant/studio",
            json!({"CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT":"1"}),
            "tenant/studio",
            1_000_000,
            Some(967_000),
        ),
        (
            "tenant/studio",
            json!({"CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT":"1","CLAUDE_CODE_MAX_CONTEXT_TOKENS":"250000"}),
            "tenant/studio",
            250_000,
            Some(217_000),
        ),
        (
            "claude-sonnet-latest",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"600000"}),
            "claude-sonnet-latest",
            600_000,
            Some(567_000),
        ),
        (
            "tenant/studio[1M]",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"250000"}),
            "tenant/studio[1m]",
            1_000_000,
            Some(967_000),
        ),
        (
            "tenant/studio[1m]",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"1200000"}),
            "tenant/studio[1m]",
            1_200_000,
            Some(1_167_000),
        ),
        (
            "tenant/studio[1M]",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"250000","CLAUDE_CODE_DISABLE_1M_CONTEXT":"1"}),
            "tenant/studio[1M]",
            250_000,
            Some(217_000),
        ),
        (
            "tenant/studio[1m]",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"250000","DISABLE_COMPACT":"1"}),
            "tenant/studio[1m]",
            250_000,
            None,
        ),
        (
            "tenant/known",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"250000"}),
            "tenant/known",
            200_000,
            Some(167_000),
        ),
        (
            "tenant/known",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"250000","DISABLE_AUTO_COMPACT":"1"}),
            "tenant/known",
            200_000,
            None,
        ),
        (
            "tenant/known",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"250000","DISABLE_COMPACT":"true"}),
            "tenant/known",
            250_000,
            None,
        ),
        (
            "tenant/known[1m]",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"250000","DISABLE_COMPACT":"1","CLAUDE_CODE_DISABLE_1M_CONTEXT":"1"}),
            "tenant/known[1m]",
            200_000,
            None,
        ),
        (
            "tenant/studio",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"32000"}),
            "tenant/studio",
            32_000,
            Some(-1_000),
        ),
        (
            "tenant/studio",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"-250000"}),
            "tenant/studio",
            1_000_000,
            Some(967_000),
        ),
        (
            "tenant/studio",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"320000","CLAUDE_CODE_AUTO_COMPACT_WINDOW":"230000"}),
            "tenant/studio",
            230_000,
            Some(197_000),
        ),
    ] {
        let settings = json!({"env":env,"modelOverrides":{"claude-sonnet-4-6":"tenant/known"}});
        let output = noa_code_in_state(
            None,
            &[
                "-p",
                "--no-session-persistence",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--model",
                model,
                "--settings",
                &settings.to_string(),
            ],
            &request,
            None,
            Some(&workspace.0),
        );
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(!stderr.contains("unrecognized_model"), "{stderr}");
        let reply: Value = serde_json::from_str(stdout.trim()).unwrap();
        let context = &reply["response"]["response"];
        assert_eq!(context["model"], expected_model, "{model} {env}");
        assert_eq!(context["maxTokens"], limit, "{model} {env}");
        assert_eq!(context["rawMaxTokens"], limit, "{model} {env}");
        assert_eq!(
            context["isAutoCompactEnabled"],
            threshold.is_some(),
            "{model} {env}"
        );
        assert_eq!(
            context["autoCompactThreshold"],
            json!(threshold),
            "{model} {env}"
        );
    }
}

#[test]
fn disable_compact_reports_the_disabled_slash_command_without_starting_a_model() {
    for streamed in [false, true] {
        let mut args = vec![
            "-p",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--verbose",
            "--settings",
            r#"{"env":{"DISABLE_COMPACT":"1"}}"#,
        ];
        let input = if streamed {
            args.extend(["--input-format", "stream-json"]);
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"/compact\"}}\n"
        } else {
            args.push("/compact");
            ""
        };
        let output = noa_code(None, &args, input);
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        let result = stdout
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|event| event["type"] == "result")
            .unwrap();
        assert_eq!(
            result["result"],
            "/compact isn't available in this environment."
        );
        assert_eq!(result["num_turns"], 0);
    }
}

#[test]
fn sdk_extended_model_selection_changes_the_reported_context_limit() {
    let workspace = Workspace::new();
    let frames = [
        json!({"type":"control_request","request_id":"plain","request":{"subtype":"get_context_usage"}}),
        json!({"type":"control_request","request_id":"select","request":{"subtype":"set_model","model":"sonnet[1m]"}}),
        json!({"type":"control_request","request_id":"extended","request":{"subtype":"get_context_usage"}}),
    ];
    let input = frames.map(|frame| format!("{frame}\n")).concat();
    let output = noa_code_in_state(
        None,
        &[
            "-p",
            "--no-session-persistence",
            "--no-compaction",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--model",
            "sonnet",
            "--settings",
            r#"{"env":{"ANTHROPIC_DEFAULT_SONNET_MODEL":"claude-sonnet-4-6"}}"#,
            "--cwd",
            workspace.0.to_str().unwrap(),
        ],
        &input,
        None,
        Some(&workspace.0),
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let events: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let response = |id: &str| {
        &events
            .iter()
            .find(|event| event["response"]["request_id"] == id)
            .unwrap()["response"]["response"]
    };
    assert_eq!(response("plain")["model"], "claude-sonnet-4-6");
    assert_eq!(response("plain")["maxTokens"], 200_000);
    assert_eq!(response("select")["model"], "claude-sonnet-4-6[1m]");
    assert_eq!(response("extended")["model"], "claude-sonnet-4-6[1m]");
    assert_eq!(response("extended")["maxTokens"], 1_000_000);
}

#[test]
fn model_restriction_warnings_follow_the_output_format_for_configured_models() {
    let workspace = Workspace::new();
    for (format, from_environment) in [
        ("text", false),
        ("json", true),
        ("stream-json", true),
        ("stream-json", false),
    ] {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0);
        let mut settings = json!({"availableModels": ["opus"]});
        if from_environment {
            command.env("ANTHROPIC_MODEL", "sonnet");
        } else {
            settings["model"] = json!("sonnet");
        }
        let output = command
            .args([
                "-p",
                "--no-session-persistence",
                "--verbose",
                "--output-format",
                format,
                "--settings",
                &settings.to_string(),
                "/effort status",
            ])
            .output()
            .unwrap();
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        if format == "text" {
            assert!(
                stderr.contains("Model \"sonnet\" is restricted by your organization's settings."),
                "{stderr}"
            );
        } else {
            assert!(stderr.is_empty(), "{stderr}");
            assert_eq!(
                stdout.contains("model_restriction"),
                format == "stream-json",
                "{stdout}"
            );
        }
    }
}
