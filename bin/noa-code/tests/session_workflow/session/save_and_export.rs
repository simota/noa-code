use super::support::append_torn_tail;
use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::private;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;

#[test]
fn an_unsaved_conversation_can_be_saved_listed_exported_and_forked() {
    let workspace = Workspace::new();
    let dir = workspace.path("");
    let dir = dir.to_str().unwrap();
    let server = FakeAnthropic::answering(&["First answer.", "Second answer."]);
    let output = noa_code(
        Some(&server),
        &[
            "repl",
            "--plain",
            "--cwd",
            dir,
            "--permissions",
            "read-only",
        ],
        "first question\n/save work.jsonl\nsecond question\n/export work.md\n/export work.md\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("Saved to "), "{stdout}");
    assert!(stdout.contains("Transcript written to "), "{stdout}");
    assert!(stderr.contains("Cannot write transcript"), "{stderr}");
    assert_eq!(server.requests().len(), 2);

    let session = workspace.path("work.jsonl");
    let saved = std::fs::read_to_string(&session).unwrap();
    assert!(private(&session));
    assert!(saved.contains("first question") && saved.contains("First answer."));
    assert!(saved.contains("second question") && saved.contains("Second answer."));
    assert!(saved.contains("\"completed_report\":\"Second answer.\""));

    let transcript = std::fs::read_to_string(workspace.path("work.md")).unwrap();
    assert!(private(&workspace.path("work.md")));
    for expected in [
        "## Task 1\n\nfirst question\n",
        "### Assistant\n\nFirst answer.\n",
        "## Task 2\n\nsecond question\n",
        "### Assistant\n\nSecond answer.\n",
        "- Permissions: read-only",
    ] {
        assert!(transcript.contains(expected), "{expected:?}\n{transcript}");
    }

    let listed = noa_code(None, &["sessions", dir], "");
    let (stdout, stderr) = text(&listed);
    assert!(listed.status.success(), "{stderr}");
    assert!(
        stdout.contains("work.jsonl  ·  completed  ·  just now  ·  2 tasks  ·  anthropic /"),
        "{stdout}"
    );
    assert!(
        stdout.contains("\n   Last task: second question"),
        "{stdout}"
    );

    let complete = std::fs::read(&session).unwrap();
    append_torn_tail(&session);
    let before_fork = std::fs::read(&session).unwrap();
    let fork = workspace.path("fork.jsonl");
    let server = FakeAnthropic::answering(&["Third answer."]);
    let output = noa_code(
        Some(&server),
        &[
            "exec",
            "--resume",
            session.to_str().unwrap(),
            "--session",
            fork.to_str().unwrap(),
            "third question",
        ],
        "",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("Third answer."));
    assert!(
        std::fs::read(&session).unwrap() == before_fork,
        "fork altered the source"
    );
    assert!(
        std::fs::read(&fork).unwrap().starts_with(&complete),
        "fork lost complete records"
    );
    let sent = user_texts(&server.requests()[0]);
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert!(sent[0].ends_with("first question"));
    assert_eq!(sent[1..], ["second question", "third question"]);

    let exported = noa_code(None, &["export", fork.to_str().unwrap()], "");
    let (stdout, stderr) = text(&exported);
    assert!(exported.status.success(), "{stderr}");
    assert!(stdout.contains("## Task 3\n\nthird question\n"), "{stdout}");
    assert!(stdout.contains("- Status: completed"), "{stdout}");
    assert!(
        stdout.contains("## Final report\n\nThird answer.\n"),
        "{stdout}"
    );
}

#[test]
fn forking_never_overwrites_an_existing_file() {
    let workspace = Workspace::new();
    let dir = workspace.path("");
    let server = FakeAnthropic::answering(&["Answer."]);
    let session = workspace.path("work.jsonl");
    let output = noa_code(
        Some(&server),
        &[
            "exec",
            "--cwd",
            dir.to_str().unwrap(),
            "--permissions",
            "read-only",
            "--session",
            session.to_str().unwrap(),
            "question",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let existing = workspace.path("existing.jsonl");
    std::fs::write(&existing, "keep").unwrap();
    let output = noa_code(
        Some(&server),
        &[
            "exec",
            "--resume",
            session.to_str().unwrap(),
            "--session",
            existing.to_str().unwrap(),
            "follow up",
        ],
        "",
    );
    let (_, stderr) = text(&output);
    assert!(!output.status.success());
    assert!(stderr.contains("cannot fork into"), "{stderr}");
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "keep");
}

#[test]
fn a_fork_rejected_at_startup_leaves_no_file_behind() {
    let workspace = Workspace::new();
    let dir = workspace.path("");
    let server = FakeAnthropic::answering(&["Answer.", "Follow-up answer."]);
    let session = workspace.path("work.jsonl");
    let output = noa_code(
        Some(&server),
        &[
            "exec",
            "--cwd",
            dir.to_str().unwrap(),
            "--permissions",
            "read-only",
            "--session",
            session.to_str().unwrap(),
            "question",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let fork = workspace.path("fork.jsonl");
    let fork_args = |extra: &[&'static str]| {
        let mut args = vec![
            "exec".to_owned(),
            "--resume".to_owned(),
            session.to_str().unwrap().to_owned(),
            "--session".to_owned(),
            fork.to_str().unwrap().to_owned(),
        ];
        args.extend(extra.iter().map(|arg| (*arg).to_owned()));
        args.push("follow up".to_owned());
        args
    };
    let rejected = fork_args(&["--provider", "openai"]);
    append_torn_tail(&session);
    let original = std::fs::read(&session).unwrap();
    let rejected: Vec<&str> = rejected.iter().map(String::as_str).collect();
    let output = noa_code(Some(&server), &rejected, "");
    assert!(!output.status.success());
    assert!(text(&output).1.contains("must match the saved session"));
    assert!(!fork.exists());
    assert!(
        std::fs::read(&session).unwrap() == original,
        "rejected fork altered the source"
    );
    let accepted = fork_args(&[]);
    let accepted: Vec<&str> = accepted.iter().map(String::as_str).collect();
    let output = noa_code(Some(&server), &accepted, "");
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(text(&output).0.contains("Follow-up answer."));
    assert!(private(&fork));
}

#[test]
fn terminal_export_offers_clipboard_and_private_file_for_saved_conversation() {
    let workspace = Workspace::new();
    let session = workspace.path("conversation.jsonl");
    let config = noa_code_agent::SessionConfig {
        cwd: workspace.0.clone(),
        provider: "anthropic".into(),
        model: "claude-sonnet-5-5".into(),
        effort: "medium".into(),
        permissions: "default".into(),
        compaction: false,
        system: "Export fixture".into(),
        agent: None,
    };
    let history = [
        noa_code_core::Message {
            role: noa_code_core::Role::User,
            blocks: vec![noa_code_core::Block::Text("First question.".into())],
        },
        noa_code_core::Message {
            role: noa_code_core::Role::Assistant,
            blocks: vec![noa_code_core::Block::Text("First answer.".into())],
        },
    ];
    drop(
        noa_code_agent::Session::save(
            &session,
            config,
            &history,
            Some(&noa_code_core::StopReason::EndTurn),
        )
        .unwrap(),
    );
    let cli_config = workspace.path("config");
    std::fs::create_dir(&cli_config).unwrap();
    std::fs::write(
        cli_config.join("settings.json"),
        r#"{"disableAgentView":true}"#,
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &cli_config)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm-256color");
        command
    };
    let args = [
        "--trust-project-instructions",
        "--resume",
        session.to_str().unwrap(),
    ];
    let saved = terminal_sequence_with_stdout(
        command(),
        &args,
        &[
            ("Enter send", "/export\r"),
            ("Save to a file", "\x1b[B\r"),
            ("Save transcript to a new file", ""),
            ("Enter reply", "archive.txt\r"),
            ("Transcript written to", ""),
            ("Enter send", "/export archive.txt\r"),
            ("Cannot write transcript:", ""),
            ("Enter send", "\x04\x04"),
        ],
        true,
    );
    assert!(saved.status.success(), "{}", text(&saved).1);
    let destination = workspace.path("archive.txt");
    assert!(private(&destination));
    let exported = std::fs::read_to_string(&destination).unwrap();
    assert!(exported.contains("First question.") && exported.contains("First answer."));
    assert!(!exported.contains("/export"));
    assert_eq!(
        noa_code_agent::Session::read(&session).unwrap().messages,
        history
    );

    let copied = terminal_sequence_with_stdout(
        command(),
        &args,
        &[
            ("Enter send", "/export\r"),
            ("Copy to clipboard", "\r"),
            ("Transcript sent to the terminal clipboard.", ""),
            ("Enter send", "\x04\x04"),
        ],
        true,
    );
    let (_, screen) = text(&copied);
    assert!(copied.status.success(), "{screen}");
    let clipboard = screen
        .split_once("\x1b]52;c;")
        .unwrap()
        .1
        .split_once('\x07')
        .unwrap()
        .0;
    assert!(clipboard.starts_with("IyBub2EtY29kZSB0cmFuc2NyaXB0"));
    assert_eq!(clipboard.len(), exported.len().div_ceil(3) * 4);
    assert_eq!(
        noa_code_agent::Session::read(&session).unwrap().messages,
        history
    );
}

#[test]
fn plain_save_and_export_without_a_path_explain_their_usage_instead_of_prompting() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&[]);
    let output = noa_code(
        Some(&server),
        &[
            "repl",
            "--plain",
            "--cwd",
            workspace.path("").to_str().unwrap(),
            "--permissions",
            "read-only",
        ],
        "/save\n/export   \n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("Use /save <path>"), "{stdout}");
    assert!(stdout.contains("Use /export <path>"), "{stdout}");
    assert!(server.requests().is_empty());
}
