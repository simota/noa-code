use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn model_allowlist_resolves_startup_choices_and_the_enforced_default() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    for (model, settings, expected, restricted) in [
        (
            "sonnet",
            json!({"availableModels":["sonnet","claude-sonnet-4-6"]}),
            "claude-sonnet-4-6",
            true,
        ),
        (
            "sonnet[1m]",
            json!({"availableModels":["sonnet","claude-sonnet-4-6"]}),
            "claude-sonnet-4-6[1m]",
            true,
        ),
        (
            "sonnet[1m]",
            json!({"availableModels":["sonnet","claude-sonnet-4-5"]}),
            "claude-opus-5-5",
            true,
        ),
        (
            "claude-sonnet-5-5",
            json!({"availableModels":["sonnet","claude-sonnet-4-6"]}),
            "claude-opus-5-5",
            true,
        ),
        (
            "haiku",
            json!({"availableModels":[]}),
            "claude-opus-5-5",
            true,
        ),
        (
            "default",
            json!({"availableModels":["haiku","sonnet"],"enforceAvailableModels":true}),
            "claude-haiku-5-5",
            false,
        ),
        (
            "sonnet",
            json!({"availableModels":["sonnet"]}),
            "claude-sonnet-5-5",
            false,
        ),
        (
            "opus",
            json!({"availableModels":["sonnet"]}),
            "claude-opus-5-5",
            false,
        ),
        (
            "opusplan",
            json!({"availableModels":["opus"]}),
            "claude-opus-5-5",
            true,
        ),
        (
            "opusplan",
            json!({"availableModels":["sonnet"]}),
            "claude-sonnet-5-5",
            false,
        ),
    ] {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .args([
                "-p",
                "--no-session-persistence",
                "--output-format",
                "stream-json",
                "--verbose",
                "--settings",
                &settings.to_string(),
                "--model",
                model,
                "/effort status",
            ])
            .output()
            .unwrap();
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(stderr.is_empty(), "{stderr}");
        let events = stdout
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        let init_index = events
            .iter()
            .position(|event| event["type"] == "system" && event["subtype"] == "init")
            .unwrap();
        let init = &events[init_index];
        assert_eq!(init["model"], expected);
        let warnings: Vec<_> = events
            .iter()
            .filter(|event| event.get("model_restriction").is_some())
            .collect();
        assert_eq!(warnings.len(), usize::from(restricted), "{stdout}");
        if restricted {
            let event = &events[init_index + 1];
            assert_eq!(warnings[0], event);
            assert_eq!(event["type"], "system");
            assert_eq!(event["subtype"], "informational");
            assert_eq!(event["level"], "warning");
            assert_eq!(event["isMeta"], false);
            assert_eq!(event["session_id"], init["session_id"]);
            assert_ne!(event["uuid"], init["uuid"]);
            assert!(
                event["timestamp"]
                    .as_str()
                    .is_some_and(|time| time.len() == 24 && time.ends_with('Z'))
            );
            assert_eq!(
                event["content"],
                format!(
                    "Model \"{model}\" is restricted by your organization's settings. Using {expected} instead."
                )
            );
            assert_eq!(
                event["model_restriction"],
                json!({"requested_model": model, "effective_model": expected, "at": "start"})
            );
        }
    }

    let source = workspace.path("session.jsonl");
    let messages = [
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Original request.".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Original answer.".into())],
        },
    ];
    drop(
        Session::save(
            &source,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-sonnet-5-5".into(),
                effort: "medium".into(),
                permissions: "workspace-write".into(),
                compaction: true,
                system: "Fixture.".into(),
                agent: None,
            },
            &messages,
            Some(&StopReason::EndTurn),
        )
        .unwrap(),
    );
    let original = std::fs::read(&source).unwrap();
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .args(["-p", "--resume"])
        .arg(&source)
        .args([
            "--output-format",
            "stream-json",
            "--verbose",
            "--settings",
            r#"{"availableModels":["opus"]}"#,
            "/effort status",
        ])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    assert!(!stdout.contains("model_restriction"), "{stdout}");
    let init = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|event| event["type"] == "system" && event["subtype"] == "init")
        .unwrap();
    assert_eq!(init["model"], "claude-opus-5-5");
    assert!(std::fs::read(&source).unwrap().starts_with(&original));
    assert_eq!(Session::read(&source).unwrap().messages, messages);
}

#[test]
fn resumed_model_selection_honors_launch_overrides_and_preserves_the_saved_history() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    let source = workspace.path("saved.jsonl");
    let messages = [
        Message {
            role: Role::User,
            blocks: vec![Block::Text("An earlier instruction.".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("An earlier reply.".into())],
        },
    ];
    drop(
        Session::save(
            &source,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                effort: "medium".into(),
                permissions: "workspace-write".into(),
                compaction: true,
                system: "Fixture.".into(),
                agent: None,
            },
            &messages,
            Some(&StopReason::EndTurn),
        )
        .unwrap(),
    );
    let original = std::fs::read(&source).unwrap();
    let invocation = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .args(["-p", "--resume"])
            .arg(&source)
            .args(["--output-format", "stream-json", "--verbose"]);
        command
    };
    for (flag, env, settings, expected, warning) in [
        (
            Some("opus"),
            Some(("ANTHROPIC_MODEL", "haiku")),
            json!({"model":"haiku"}),
            "claude-opus-5-5",
            false,
        ),
        (
            Some("default"),
            Some(("ANTHROPIC_MODEL", "haiku")),
            json!({}),
            "claude-opus-5-5",
            false,
        ),
        (
            None,
            Some(("ANTHROPIC_MODEL", "haiku")),
            json!({"model":"opus"}),
            "claude-haiku-5-5",
            false,
        ),
        (
            None,
            Some(("ANTHROPIC_DEFAULT_MODEL", "claude-haiku-5-5")),
            json!({}),
            "claude-haiku-5-5",
            false,
        ),
        (
            None,
            None,
            json!({"env":{"ANTHROPIC_DEFAULT_MODEL":"claude-haiku-5-5"}}),
            "claude-haiku-5-5",
            false,
        ),
        (
            None,
            Some(("ANTHROPIC_DEFAULT_MODEL", "claude-haiku-5-5")),
            json!({"model":"opus"}),
            "claude-sonnet-4-6",
            false,
        ),
        (
            None,
            Some(("ANTHROPIC_DEFAULT_MODEL", "claude-haiku-5-5")),
            json!({"availableModels":["haiku","sonnet"],"enforceAvailableModels":true}),
            "claude-sonnet-4-6",
            false,
        ),
        (
            None,
            Some(("ANTHROPIC_DEFAULT_SONNET_MODEL", "claude-sonnet-4-5")),
            json!({}),
            "claude-opus-5-5",
            false,
        ),
        (
            None,
            Some(("ANTHROPIC_DEFAULT_OPUS_MODEL", "claude-opus-4-6")),
            json!({}),
            "claude-opus-4-6[1m]",
            false,
        ),
        (
            Some("opus"),
            Some(("ANTHROPIC_DEFAULT_OPUS_MODEL", "claude-opus-4-6")),
            json!({}),
            "claude-opus-4-6",
            false,
        ),
        (
            None,
            None,
            json!({"model":"haiku"}),
            "claude-haiku-5-5",
            false,
        ),
        (
            None,
            None,
            json!({"model":"opusplan"}),
            "claude-sonnet-5-5",
            false,
        ),
        (
            None,
            None,
            json!({"availableModels":["haiku"],"model":"haiku"}),
            "claude-haiku-5-5",
            false,
        ),
        (
            Some("haiku"),
            None,
            json!({"availableModels":["opus"]}),
            "claude-opus-5-5",
            true,
        ),
        (
            Some("haiku"),
            None,
            json!({"availableModels":["opus","sonnet"],"model":"opus"}),
            "claude-sonnet-4-6",
            true,
        ),
        (
            Some("haiku"),
            Some(("ANTHROPIC_MODEL", "opus")),
            json!({"availableModels":["opus","sonnet"]}),
            "claude-opus-5-5",
            true,
        ),
        (
            Some("haiku"),
            Some(("ANTHROPIC_DEFAULT_MODEL", "claude-opus-4-8")),
            json!({"availableModels":["opus","sonnet"]}),
            "claude-opus-4-8",
            true,
        ),
        (
            None,
            None,
            json!({"availableModels":["opus","sonnet"],"model":"haiku"}),
            "claude-sonnet-4-6",
            true,
        ),
        (
            None,
            Some(("ANTHROPIC_MODEL", "haiku")),
            json!({"availableModels":["opus","sonnet"]}),
            "claude-opus-5-5",
            true,
        ),
    ] {
        let mut command = invocation();
        command.args([
            "--no-session-persistence",
            "--settings",
            &settings.to_string(),
        ]);
        if let Some(flag) = flag {
            command.args(["--model", flag]);
        }
        if let Some((name, value)) = env {
            command.env(name, value);
        }
        let output = command.arg("/effort status").output().unwrap();
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(stderr.is_empty(), "{stderr}");
        let events: Vec<Value> = stdout
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let init = events
            .iter()
            .position(|event| event["subtype"] == "init")
            .unwrap();
        assert_eq!(
            events[init]["model"], expected,
            "{flag:?} {env:?} {settings}"
        );
        if warning {
            let requested = flag
                .or(env.map(|(_, model)| model))
                .or(settings["model"].as_str())
                .unwrap();
            assert_eq!(
                events[init + 1]["model_restriction"],
                json!({
                    "at": "start", "requested_model": requested, "effective_model": expected
                })
            );
        } else {
            assert!(
                events
                    .iter()
                    .all(|event| event.get("model_restriction").is_none())
            );
        }
        assert_eq!(std::fs::read(&source).unwrap(), original);
    }

    let output = invocation()
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .args(["--model", "claude-haiku-5-5", "An additional instruction."])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(!output.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains(r#""model":"claude-haiku-5-5""#),
        "{stdout}\n{stderr}"
    );
    assert!(std::fs::read(&source).unwrap().starts_with(&original));
    let saved = Session::read(&source).unwrap();
    assert!(saved.messages.starts_with(&messages));
    assert_eq!(saved.config.model, "claude-haiku-5-5");
}
