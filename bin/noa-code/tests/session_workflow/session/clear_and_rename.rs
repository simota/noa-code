use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;
use std::process::Stdio;

#[test]
fn clear_and_its_aliases_start_independent_saved_conversations() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let first_id = "550e8400-e29b-41d4-a716-446655440000";
    let server = FakeAnthropic::answering(&[
        "Old answer.",
        "Second answer.",
        "Third answer.",
        "Fourth answer.",
    ]);
    let output = noa_code_in_state(
        Some(&server),
        &[
            "--plain",
            "--cwd",
            cwd,
            "--session-id",
            first_id,
            "first task",
        ],
        "/clear First session\nsecond task\n/reset Second session\nthird task\n/new Third session\nfourth task\n/exit\n",
        None,
        Some(&storage.0),
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stdout.matches("Started a new conversation.").count(), 3);
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    for (request, task) in
        requests
            .iter()
            .zip(["first task", "second task", "third task", "fourth task"])
    {
        let texts = user_texts(request);
        assert_eq!(texts.len(), 1, "{texts:?}");
        assert!(texts[0].ends_with(task), "{texts:?}");
        assert_eq!(request["messages"].as_array().unwrap().len(), 1);
    }
    let directory = storage.path("noa-code/sessions");
    let transcripts: Vec<_> = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| {
            noa_code_agent::Session::read(&entry.unwrap().path().join("interactive.jsonl")).unwrap()
        })
        .collect();
    assert_eq!(transcripts.len(), 4);
    for (name, report) in [
        (Some("First session"), "Old answer."),
        (Some("Second session"), "Second answer."),
        (Some("Third session"), "Third answer."),
        (None, "Fourth answer."),
    ] {
        assert!(transcripts.iter().any(|session| {
            session.name.as_deref() == name && session.completed_report.as_deref() == Some(report)
        }));
    }
    let first = directory.join(first_id).join("interactive.jsonl");
    assert_eq!(
        noa_code_agent::Session::read(&first)
            .unwrap()
            .name
            .as_deref(),
        Some("First session")
    );
}

#[test]
fn rewind_can_reopen_the_session_before_clear_without_sending_a_turn() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    let source = workspace.path("previous.jsonl");
    let mut session = Session::save(
        &source,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "high".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: "Fixture.".into(),
            agent: None,
        },
        &[
            Message {
                role: Role::User,
                blocks: vec![Block::Text("Earlier request.".into())],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("Earlier answer.".into())],
            },
        ],
        Some(&StopReason::EndTurn),
    )
    .unwrap();
    session.complete("Earlier answer.").unwrap();
    drop(session);
    let settings = json!({
        "model":"sonnet",
        "hooks":{
            "PreModelSwitch":[{"matcher":"claude-sonnet-5-5","hooks":[{"type":"command","command":"touch unexpected-pre; exit 2"}]}],
            "PostModelSwitch":[{"matcher":"claude-sonnet-5-5","hooks":[{"type":"command","command":"cat > rewind-model.json"}]}]
        }
    }).to_string();
    let mut child = noa_code_command(None, None)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("XDG_STATE_HOME", &workspace.0)
        .args(["--plain", "--resume"])
        .arg(&source)
        .args(["--settings", &settings])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(
        b"/clear Archived\n/model haiku\n/rewind\n/rewind previous\n/export restored.md\n/rewind previous\n/exit\n",
        ).unwrap();
    let output = child.wait_with_output().unwrap();
    let (out, err) = text(&output);
    assert!(output.status.success(), "{err}");
    assert!(
        out.contains("0. /resume ") && out.contains("(previous session)"),
        "{out}"
    );
    assert_eq!(
        out.matches("Resumed previous conversation.").count(),
        1,
        "{out}"
    );
    assert!(out.contains("No previous session to resume."), "{out}");
    let restored = std::fs::read_to_string(workspace.path("restored.md")).unwrap();
    assert!(restored.contains("Earlier request.") && restored.contains("Earlier answer."));
    let saved = Session::read(&source).unwrap();
    assert_eq!(saved.name.as_deref(), Some("Archived"));
    assert_eq!(saved.messages.len(), 2);
    assert!(!workspace.path("noa-code/sessions").exists());
    assert!(!workspace.path("unexpected-pre").exists());
    let input: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("rewind-model.json")).unwrap())
            .unwrap();
    assert_eq!(input["source"], "resume");
    assert_eq!(input["from_model"], "claude-haiku-5-5");
    assert_eq!(input["to_model"], "claude-sonnet-5-5");
    assert_eq!(input["requested_model"], "claude-sonnet-5-5");
    assert_eq!(input["transcript_path"], json!(source));
}

#[test]
fn clear_keeps_the_current_history_if_it_cannot_archive_a_memory_session() {
    let workspace = Workspace::new();
    let state = workspace.path("unusable-state-directory");
    std::fs::write(&state, "occupied").unwrap();
    let server = FakeAnthropic::answering(&["First.", "Continued."]);
    let output = noa_code_in_state(
        Some(&server),
        &[
            "repl",
            "--plain",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "first task",
        ],
        "/clear Old session\nfollow-up\n/exit\n",
        None,
        Some(&state),
    );
    let (_, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("Cannot start a new conversation"),
        "{stderr}"
    );
    let requests = server.requests();
    let tasks = user_texts(&requests[1]);
    assert_eq!(tasks.len(), 2);
    assert!(tasks[0].ends_with("first task"), "{tasks:?}");
    assert!(tasks[1].ends_with("follow-up"), "{tasks:?}");
}

#[test]
fn print_clear_labels_the_previous_session_without_sending_a_request() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let id = "550e8400-e29b-41d4-a716-446655440000";
    let server = FakeAnthropic::answering(&["First answer."]);
    let first = noa_code_in_state(
        Some(&server),
        &["-p", "--cwd", cwd, "--session-id", id, "first task"],
        "",
        None,
        Some(&storage.0),
    );
    assert!(first.status.success(), "{}", text(&first).1);
    let path = storage.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let before = std::fs::read(&path).unwrap();
    let output = noa_code_in_state(
        None,
        &[
            "-p",
            "-r",
            id,
            "--output-format",
            "json",
            "/clear Archived session",
        ],
        "",
        None,
        Some(&storage.0),
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(result["local_command"], "clear");
    assert_eq!(result["num_turns"], 0);
    assert_eq!(result["result"], "");
    assert_ne!(result["session_id"], id);
    assert!(result["stop_reason"].is_null());
    assert!(std::fs::read(&path).unwrap().starts_with(&before));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(saved.name.as_deref(), Some("Archived session"));
    assert_eq!(saved.completed_report.as_deref(), Some("First answer."));
}

#[test]
fn rename_replaces_the_searchable_name_without_adding_a_model_message() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let server = FakeAnthropic::answering(&["First response.", "Resumed response."]);
    let first = noa_code_in_state(
        Some(&server),
        &["--plain", "--cwd", cwd, "-n", "Original name", "first task"],
        "/rename Release checks\n/exit\n",
        None,
        Some(&storage.0),
    );
    assert!(first.status.success(), "{}", text(&first).1);
    assert!(text(&first).0.contains("Session name: Release checks"));
    let old = noa_code_in_state(
        Some(&server),
        &["-p", "--cwd", cwd, "--resume", "Original name", "follow-up"],
        "",
        None,
        Some(&storage.0),
    );
    assert!(!old.status.success());
    assert!(text(&old).1.contains("no matching session ID or name"));
    let next = noa_code_in_state(
        Some(&server),
        &["-p", "--cwd", cwd, "-r", "Release checks", "follow-up"],
        "",
        None,
        Some(&storage.0),
    );
    assert!(next.status.success(), "{}", text(&next).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let tasks = user_texts(&requests[1]);
    assert_eq!(tasks.len(), 2);
    assert!(tasks[0].ends_with("first task"), "{tasks:?}");
    assert!(tasks[1].ends_with("follow-up"), "{tasks:?}");
}

#[test]
fn clear_and_branch_save_the_first_conversation_under_the_hook_session_id() {
    for command in ["/clear", "/branch copy"] {
        let state = Workspace::new();
        let config = Workspace::new();
        let workspace = Workspace::new();
        let hook_input = workspace.path("hook.json");
        std::fs::write(
            config.path("settings.json"),
            json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
                "type":"command", "command":format!("cat > '{}'", hook_input.display())
            }]}]}})
            .to_string(),
        )
        .unwrap();
        let server = FakeAnthropic::answering(&["The answer."]);
        let mut child = noa_code_command(Some(&server), None)
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .current_dir(&workspace.0)
            .args(["repl", "--plain", "--trust-project-instructions"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("question\n{command}\n").as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{command}: {:?}", text(&output));
        let input: Value =
            serde_json::from_slice(&std::fs::read(&hook_input).expect("hook input")).unwrap();
        let id = input["session_id"].as_str().unwrap();
        let saved = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
        assert!(saved.is_file(), "{command} {id}: {:?}", text(&output));
    }
}
