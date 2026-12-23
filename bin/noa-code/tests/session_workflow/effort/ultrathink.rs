use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use std::process::Stdio;

#[test]
fn interactive_ultrathink_shows_the_one_turn_effort_in_the_draft() {
    let workspace = Workspace::new();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", workspace.path("state"))
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "https://api.anthropic.com")
        .env("CLAUDE_CODE_DISABLE_ULTRATHINK", "0");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
            "--effort",
            "medium",
        ],
        &[
            ("Enter send", "Compare the options. ultrathink"),
            ("Ultrathink · xhigh for this prompt", "\x03"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("Ultrathink · xhigh for this prompt"),
        "{screen}"
    );
}

#[test]
fn resumed_ultrathink_uses_the_latest_turn_effort_only_for_the_continuation() {
    use noa_code_agent::{MessageLog, Session, SessionConfig, SessionResume, TaskInput};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    let path = workspace.path("terminated.jsonl");
    let mut journal = Session::create(
        &path,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
            permissions: "read-only".into(),
            compaction: false,
            system: String::new(),
            agent: None,
        },
    )
    .unwrap()
    .into_journal();
    journal.set_next_task(Some(TaskInput {
        text: "Compare the options. ultrathink".into(),
        findings: None,
        handoff: None,
        checkpoint: None,
        message_uuid: None,
        turn_effort: Some("xhigh".into()),
        invoked_skills: Vec::new(),
    }));
    journal
        .append(
            &Message {
                role: Role::User,
                blocks: vec![Block::Text("Compare the options. ultrathink".into())],
            },
            None,
        )
        .unwrap();
    journal
        .append(
            &Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("I compared the first option.".into())],
            },
            Some(&StopReason::Continue),
        )
        .unwrap();
    journal.working_model_recorder()("claude-haiku-5-5", "medium", Some("high")).unwrap();
    drop(journal);
    SessionResume::open(&path)
        .unwrap()
        .record_termination(true)
        .unwrap();
    let prefix = std::fs::read(&path).unwrap();
    for (resume_interrupted, arguments, expected_text, effort) in [
        ("1", &[][..], "Finish the previous prompt.", Some("high")),
        ("0", &["Start a new task."][..], "Start a new task.", None),
    ] {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("CLAUDE_CODE_RESUME_INTERRUPTED_TURN", resume_interrupted)
            .env("CLAUDE_CODE_RESUME_PROMPT", "Finish the previous prompt.")
            .args(["-p", "--resume"])
            .arg(&path)
            .args(arguments)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let saved = Session::read(&path).unwrap();
        assert_eq!(saved.config.model, "claude-haiku-5-5");
        assert_eq!(saved.config.effort, "medium");
        let input = saved.task_inputs.last().unwrap().as_ref().unwrap();
        assert_eq!(input.text, expected_text, "{}", text(&output).1);
        assert_eq!(input.turn_effort.as_deref(), effort);
    }
    assert!(std::fs::read(&path).unwrap().starts_with(&prefix));
}
