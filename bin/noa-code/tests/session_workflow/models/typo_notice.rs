use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::terminal::run_on_terminal;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn anthropic_model_typo_notice_keeps_the_requested_id_and_respects_configuration() {
    let workspace = Workspace::new();
    for (model, settings, suggestion, assumed) in [
        ("Sonet", json!({}), Some("sonnet"), false),
        ("sonnte", json!({}), Some("sonnet"), false),
        ("sonnet-4-6", json!({}), Some("claude-sonnet-4-6"), false),
        ("claud-opus-4-6x", json!({}), Some("claude-opus-4-6"), false),
        ("clade-opuz-5-5", json!({}), Some("claude-opus-5-5"), false),
        ("claud-sonnet-4-5", json!({}), None, true),
        ("claud-opus-5-1", json!({}), None, true),
        ("sonnet-4-5-20250929", json!({}), None, true),
        ("snnoet", json!({}), None, true),
        ("claude-sonnet-4-55", json!({}), None, true),
        ("sonet[1m]", json!({}), None, false),
        ("SonNet", json!({}), None, false),
        (
            "sonet",
            json!({"env":{"ANTHROPIC_BASE_URL":"https://API.ANTHROPIC.COM:443/v1"}}),
            Some("sonnet"),
            false,
        ),
        (
            "sonet",
            json!({"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:9"}}),
            None,
            true,
        ),
        (
            "sonet",
            json!({"env":{"ANTHROPIC_CUSTOM_MODEL_OPTION":"SONET"}}),
            None,
            true,
        ),
        (
            "sonet",
            json!({"env":{"ANTHROPIC_DEFAULT_SONNET_MODEL":"sonet[1m]"}}),
            None,
            true,
        ),
        (
            "sonet",
            json!({"modelPicker":{"options":[{"model":"SONET","label":"Fixture"}]}}),
            None,
            true,
        ),
        (
            "sonet",
            json!({"modelOverrides":{"claude-sonnet-4-6":"sonet"}}),
            None,
            false,
        ),
        (
            "sonet",
            json!({"env":{"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"180000"}}),
            None,
            false,
        ),
        (
            "sonet",
            json!({"env":{"CLAUDE_CODE_DISABLE_1M_CONTEXT":"1"}}),
            Some("sonnet"),
            false,
        ),
        ("sonet", json!({"autoCompactEnabled":false}), None, false),
        ("çsonnet", json!({}), None, true),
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
        let suggestions: Vec<_> = stderr
            .lines()
            .filter(|line| line.contains("Did you mean"))
            .collect();
        if let Some(suggestion) = suggestion {
            assert_eq!(
                suggestions,
                [format!(
                    "Claude Code doesn't recognize the model \"{model}\". Did you mean \"{suggestion}\"?"
                )],
                "{settings}"
            );
            assert!(
                stdout.contains(&format!("Current model: `{model}`")),
                "{stdout}"
            );
        } else {
            assert!(suggestions.is_empty(), "{model} {settings}\n{stderr}");
        }
        assert_eq!(
            stderr.contains("assumes a context window"),
            assumed,
            "{model} {settings}\n{stderr}"
        );
        if model == "çsonnet" {
            assert!(stderr.contains("model \"sonnet\""), "{stderr}");
        }
    }
}

#[test]
fn anthropic_model_typo_notice_uses_the_launch_provider_flag() {
    let workspace = Workspace::new();
    let output = noa_code_command(None, None)
        .env("XDG_CONFIG_HOME", &workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("CLAUDE_CODE_USE_BEDROCK", "1")
        .env("AWS_REGION", "us-east-1")
        .args([
            "-p",
            "--no-session-persistence",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--model",
            "sonet",
            "/model",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stderr.contains("assumes a context window"), "{stderr}");
    assert!(!stderr.contains("Did you mean"), "{stderr}");
}

#[test]
fn anthropic_model_typo_notice_is_logged_without_changing_structured_model_metadata() {
    let workspace = Workspace::new();
    let log = workspace.path("suggestion.log");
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
            "--debug-file",
            log.to_str().unwrap(),
            "--debug=hooks",
            "--settings",
            r#"{"env":{"ANTHROPIC_MODEL":"sonet"}}"#,
        ],
        "{\"type\":\"control_request\",\"request_id\":\"window\",\"request\":{\"subtype\":\"get_context_usage\",\"detail\":\"summary\"}}\n",
        None,
        Some(&workspace.0),
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let value: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(value["response"]["response"]["model"], "sonet");
    assert_eq!(value["response"]["response"]["maxTokens"], 1_000_000);
    assert!(!stderr.contains("Did you mean"), "{stderr}");
    let diagnostics = std::fs::read_to_string(log).unwrap();
    assert_eq!(diagnostics.lines().count(), 2, "{diagnostics}");
    assert!(
        diagnostics.contains("[WARN] [autocompact] \"sonet\""),
        "{diagnostics}"
    );
    assert!(
        diagnostics.contains(
            "[WARN] Claude Code doesn't recognize the model \"sonet\". Did you mean \"sonnet\"?"
        ),
        "{diagnostics}"
    );
    assert!(
        !diagnostics.contains("so it assumes a context window"),
        "{diagnostics}"
    );
}

#[test]
fn anthropic_model_typo_notice_is_visible_in_the_foreground_terminal() {
    let workspace = Workspace::new();
    let log = workspace.path("suggestion.log");
    let output = run_on_terminal(
        {
            let mut command = noa_code_command(None, None);
            command
                .env("XDG_CONFIG_HOME", &workspace.0)
                .env("XDG_STATE_HOME", &workspace.0)
                .env("ANTHROPIC_API_KEY", "fixture");
            command
        },
        &[
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--settings",
            r#"{"model":"sonet"}"#,
            "--debug-file",
            log.to_str().unwrap(),
            "--debug=hooks",
        ],
        "/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let terminal = format!("{stdout}\n{stderr}");
    assert_eq!(
        terminal
            .matches("Model \"sonet\" isn't recognized · did you mean \"sonnet\"?")
            .count(),
        1,
        "{terminal}"
    );
    assert!(!terminal.contains("context assumed"), "{terminal}");
    assert!(!log.exists());
}
