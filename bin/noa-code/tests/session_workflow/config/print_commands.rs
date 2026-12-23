use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn print_config_saves_checkpoint_preferences_without_opening_a_model() {
    let workspace = Workspace::new();
    let config = workspace.path("settings.json");
    std::fs::write(
        &config,
        r#"{"theme":"dark","fileCheckpointingEnabled":true}"#,
    )
    .unwrap();
    let command = |text: &str| {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CONFIG_DIR", &workspace.0)
            .args(["-p", "--output-format", "json", text])
            .stdin(Stdio::null());
        command
    };
    let result = command("/config checkpoints=true checkpoints=false")
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", text(&result).1);
    let reply: Value = serde_json::from_str(text(&result).0.trim()).unwrap();
    assert_eq!(reply["local_command"], "config");
    assert_eq!(reply["num_turns"], 0);
    assert_eq!(
        reply["result"],
        "Set Rewind code (checkpoints) to true\nSet Rewind code (checkpoints) to false"
    );
    let disabled = command("/config checkpoints=true")
        .env("CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING", "1")
        .output()
        .unwrap();
    assert!(disabled.status.success(), "{}", text(&disabled).1);
    let reply: Value = serde_json::from_str(text(&disabled).0.trim()).unwrap();
    assert_eq!(
        reply["result"],
        "checkpoints isn't a /config setting. Run /config to see what's available."
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(config).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"theme":"dark","fileCheckpointingEnabled":false})
    );
}

#[test]
fn print_config_saves_verbose_without_opening_a_model() {
    let workspace = Workspace::new();
    let settings = workspace.path("settings.json");
    std::fs::write(&settings, r#"{"theme":"dark"}"#).unwrap();
    let result = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .args(["-p", "--output-format", "json", "/config verbose=true"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", text(&result).1);
    let reply: Value = serde_json::from_str(text(&result).0.trim()).unwrap();
    assert_eq!(reply["result"], "Set Verbose output to true");
    assert_eq!(reply["num_turns"], 0);
    let saved: Value = serde_json::from_slice(&std::fs::read(settings).unwrap()).unwrap();
    assert_eq!(saved, json!({"theme":"dark","verbose":true}));
}

#[test]
fn print_settings_alias_saves_auto_compact_preferences_without_opening_a_model() {
    let workspace = Workspace::new();
    let settings = workspace.path("settings.json");
    std::fs::write(&settings, r#"{"fileCheckpointingEnabled":true}"#).unwrap();
    let result = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("DISABLE_AUTO_COMPACT", "1")
        .args([
            "-p",
            "--output-format",
            "json",
            "/settings AUTOCOMPACT=ON autoCompact=maybe autoCompact=off",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", text(&result).1);
    let reply: Value = serde_json::from_str(text(&result).0.trim()).unwrap();
    assert_eq!(reply["local_command"], "config");
    assert_eq!(reply["num_turns"], 0);
    assert_eq!(
        reply["result"],
        "Set Auto-compact to true\nAuto-compact takes true or false, not \"maybe\".\nSet Auto-compact to false"
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(settings).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"fileCheckpointingEnabled":true,"autoCompactEnabled":false})
    );
}

#[test]
fn print_config_saves_thinking_without_opening_a_model() {
    let workspace = Workspace::new();
    let settings = workspace.path("settings.json");
    std::fs::write(
        &settings,
        r#"{"theme":"dark","alwaysThinkingEnabled":true}"#,
    )
    .unwrap();
    let result = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--output-format",
            "json",
            "/config thinking=invalid alwaysThinkingEnabled=off",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", text(&result).1);
    let reply: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(reply["local_command"], "config");
    assert_eq!(reply["num_turns"], 0);
    assert_eq!(
        reply["result"],
        "Thinking mode takes true or false, not \"invalid\".\nSet Thinking mode to false"
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(settings).unwrap()).unwrap();
    assert_eq!(saved, json!({"theme":"dark","alwaysThinkingEnabled":false}));
}

#[test]
fn print_config_sets_model_aliases_and_removes_the_preference_on_default() {
    let workspace = Workspace::new();
    let settings = workspace.path("settings.json");
    std::fs::write(&settings, r#"{"fileCheckpointingEnabled":true}"#).unwrap();
    let run = |input: &str, launch: &str| {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CONFIG_DIR", &workspace.0)
            .args(["-p", "--output-format", "json", "--settings", launch, input])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["local_command"], "config");
        assert_eq!(result["num_turns"], 0);
        result["result"].as_str().unwrap().to_owned()
    };
    assert_eq!(
        run("/settings MODEL=OPUS model=SONNET[1M]", "{}"),
        "Set Model to opus\nSet Model to sonnet[1m]"
    );
    let saved = || -> Value { serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap() };
    assert_eq!(
        saved(),
        json!({"model":"sonnet[1m]","fileCheckpointingEnabled":true})
    );
    assert_eq!(
        run("/config model=haiku", r#"{"availableModels":["opus"]}"#),
        "Model takes one of: default, opus, best, opus[1m]. For a specific model ID, use /model."
    );
    assert_eq!(saved()["model"], "sonnet[1m]");
    let invalid = run("/config model=claude-opus-5-5", "{}");
    assert!(invalid.ends_with("For a specific model ID, use /model."));
    assert_eq!(saved()["model"], "sonnet[1m]");
    assert_eq!(
        run("/config model=fable", "{}"),
        "Set Model to fable for this session only"
    );
    assert_eq!(saved()["model"], "sonnet[1m]");
    assert_eq!(
        run(
            "/config model=OPUSPLAN",
            r#"{"availableModels":["sonnet"]}"#
        ),
        "Set Model to opusplan"
    );
    assert_eq!(saved()["model"], "opusplan");
    assert_eq!(run("/config model=default", "{}"), "Set Model to default");
    assert_eq!(saved(), json!({"fileCheckpointingEnabled":true}));
}

#[test]
fn print_config_updates_a_resumed_sessions_model_without_a_model_turn() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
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
                model: "claude-opus-5-5".into(),
                effort: "high".into(),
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
        .env("CLAUDE_CONFIG_DIR", &workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .args(["-p", "--resume"])
        .arg(&source)
        .arg("/config model=sonnet")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(text(&output).0, "Set Model to sonnet\n");
    assert!(std::fs::read(&source).unwrap().starts_with(&original));
    let saved = Session::read(&source).unwrap();
    assert_eq!(saved.messages, messages);
    assert_eq!(saved.config.model, "claude-sonnet-5-5");
}
