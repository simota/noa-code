use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::Value;

#[test]
fn terminal_recap_accepts_focus_events_before_the_first_turn() {
    let workspace = Workspace::new();
    let settings = workspace.path("config");
    std::fs::create_dir(&settings).unwrap();
    std::fs::write(
        settings.join("settings.json"),
        r#"{"disableAgentView":true}"#,
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &settings)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("TERM", "xterm-256color");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ],
        &[
            ("Enter send", "\x1b[O\x1b[I/recap\r"),
            ("No conversation to recap.", ""),
            ("Enter send", "\x04\x04"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("\x1b[?1004h"), "{screen}");
    assert!(screen.contains("\x1b[?1004l"), "{screen}");
    assert!(screen.contains("No conversation to recap."), "{screen}");
}

#[test]
fn print_recap_does_not_append_a_turn_to_a_saved_session() {
    let workspace = Workspace::new();
    let path = workspace.path("session.jsonl");
    let config = noa_code_agent::SessionConfig {
        cwd: workspace.0.clone(),
        provider: "anthropic".into(),
        model: "claude-sonnet-5-5".into(),
        effort: "medium".into(),
        permissions: "default".into(),
        compaction: false,
        system: "Recap fixture".into(),
        agent: None,
    };
    let messages = [
        noa_code_core::Message {
            role: noa_code_core::Role::User,
            blocks: vec![noa_code_core::Block::Text("Inspect the fixture.".into())],
        },
        noa_code_core::Message {
            role: noa_code_core::Role::Assistant,
            blocks: vec![noa_code_core::Block::Text("Fixture inspected.".into())],
        },
    ];
    drop(
        noa_code_agent::Session::save(
            &path,
            config,
            &messages,
            Some(&noa_code_core::StopReason::EndTurn),
        )
        .unwrap(),
    );
    let before = std::fs::read(&path).unwrap();
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .args([
            "--bare",
            "--resume",
            path.to_str().unwrap(),
            "-p",
            "--output-format",
            "json",
            "/recap",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["local_command"], "recap");
    assert!(
        result["result"]
            .as_str()
            .unwrap()
            .starts_with("Cannot generate a session recap:")
    );
    assert_eq!(result["num_turns"], 0);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}
