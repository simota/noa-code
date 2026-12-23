use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal_with_input;
use crate::support::terminal::run_on_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;

#[test]
fn cd_carries_extra_body_through_a_private_pipe_and_applies_the_destination_override() {
    let workspace = Workspace::new();
    let origin = workspace.path("origin");
    let target = workspace.path("target");
    let next = workspace.path("next");
    std::fs::create_dir_all(origin.join(".claude")).unwrap();
    std::fs::create_dir(&target).unwrap();
    std::fs::create_dir_all(next.join(".claude")).unwrap();
    let value = json!({"metadata":{"user_id":"fixture".repeat(160_000)}}).to_string();
    std::fs::write(
        origin.join(".claude/settings.json"),
        json!({"env":{"CLAUDE_CODE_EXTRA_BODY":value}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        next.join(".claude/settings.json"),
        json!({"env":{"CLAUDE_CODE_EXTRA_BODY":"invalid-destination-fixture"}}).to_string(),
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&origin)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("CLAUDE_CODE_EXTRA_BODY", "invalid-shell-fixture");
    let confirmation = "MCP configuration? Type yes to confirm: ";
    let output = terminal_sequence_with_stdout(
        command,
        &["repl", "--plain", "--trust-project-instructions"],
        &[
            ("noa-code> ", "/cd ../target\n"),
            (confirmation, "yes\n"),
            ("noa-code> ", "/cd ../next\n"),
            (confirmation, "yes\n"),
            ("noa-code> ", "/exit\n"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(
        screen.matches("Changed working directory").count(),
        2,
        "{screen}"
    );
    let warning = "CLAUDE_CODE_EXTRA_BODY must be a JSON object";
    assert_eq!(screen.matches(warning).count(), 1, "{screen}");
    assert!(
        screen.find(warning).unwrap() > screen.rfind(confirmation).unwrap(),
        "{screen}"
    );
    assert!(!screen.contains("invalid-destination-fixture"));
    assert!(!screen.contains("invalid-shell-fixture"));
}

#[test]
fn cd_reuses_the_destination_approval_without_an_extra_body() {
    let workspace = Workspace::new();
    let origin = workspace.path("origin");
    let target = workspace.path("target");
    let config = workspace.path("config");
    for path in [&origin, &target, &config] {
        std::fs::create_dir(path).unwrap();
    }
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&origin)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("OPENAI_API_KEY", "fixture-key")
        .env("OPENAI_BASE_URL", "invalid fixture endpoint");
    let mut steps = VecDeque::from([
        ("Trust this workspace? [y/N] ", "y\n"),
        ("noa-code> ", "/cd ../target\n"),
        ("MCP configuration? Type yes to confirm: ", "yes\n"),
        ("noa-code> ", "/exit\n"),
    ]);
    let output = drive_terminal_with_input(
        command,
        &["repl", "--plain", "--provider", "openai"],
        false,
        move |output| {
            let (prompt, response) = *steps.front()?;
            let end = terminal_prompt(output, prompt)?;
            steps.pop_front();
            Some((end, response.into()))
        },
    );
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(text(&output).0.contains("Changed working directory"));
    let settings: Value =
        serde_json::from_slice(&std::fs::read(config.join(".claude.json")).unwrap()).unwrap();
    assert_eq!(
        settings["projects"][origin.to_str().unwrap()]["hasTrustDialogAccepted"],
        true
    );
    assert!(settings["projects"].get(target.to_str().unwrap()).is_none());
}

#[test]
fn cd_changes_the_saved_working_directory_and_exports_the_same_conversation() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    let origin = workspace.path("origin");
    let target = workspace.path("target");
    std::fs::create_dir(&origin).unwrap();
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("CLAUDE.md"), "Destination instructions.").unwrap();
    let transcript = workspace.path("session.jsonl");
    let messages = [
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Initial request.".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Initial answer.".into())],
        },
    ];
    let mut session = Session::save(
        &transcript,
        SessionConfig {
            cwd: origin.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "high".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: "Custom system prompt.".into(),
            agent: None,
        },
        &messages,
        Some(&StopReason::EndTurn),
    )
    .unwrap();
    session.complete("Initial answer.").unwrap();
    drop(session);
    let before = std::fs::read(&transcript).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&origin)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("XDG_STATE_HOME", &workspace.0);
    let settings = json!({"hooks":{"CwdChanged":[{"matcher":"ignored","hooks":[
        {"type":"command","command":"cat > working-directory-event.json"}
    ]}]}});
    let output = run_on_terminal(
        command,
        &[
            "repl",
            "--plain",
            "--resume",
            transcript.to_str().unwrap(),
            "--settings",
            &settings.to_string(),
        ],
        "/cd ../target\n/export history.md\n/exit\n",
    );
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(text(&output).0.contains("Changed working directory"));
    let export = std::fs::read_to_string(target.join("history.md")).unwrap();
    assert!(export.contains("Initial answer."));
    let saved = Session::read(&transcript).unwrap();
    assert_eq!(saved.config.cwd, target);
    assert_eq!(saved.messages, messages);
    assert!(saved.config.system.contains("Custom system prompt."));
    assert!(saved.config.system.contains("Destination instructions."));
    let hook: Value = serde_json::from_slice(
        &std::fs::read(target.join("working-directory-event.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(hook["hook_event_name"], "CwdChanged");
    assert_eq!(hook["old_cwd"], origin.to_str().unwrap());
    assert_eq!(hook["new_cwd"], target.to_str().unwrap());
    assert_eq!(hook["cwd"], target.to_str().unwrap());
    assert_eq!(hook["transcript_path"], transcript.to_str().unwrap());
    assert!(std::fs::read(transcript).unwrap().starts_with(&before));
}
