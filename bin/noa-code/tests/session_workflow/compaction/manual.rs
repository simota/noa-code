use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::reply_with_usage;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn compact_keeps_the_session_and_adds_a_resumable_context_boundary() {
    let workspace = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let guide = workspace.path("CLAUDE.md");
    std::fs::write(&guide, "Initial project guide.").unwrap();
    let server = FakeAnthropic::serving(vec![
        reply("Original assistant reply.", "end_turn"),
        reply_with_usage(
            "Keep the parser tests.",
            "end_turn",
            json!({"input_tokens":50,"output_tokens":10,"cache_read_input_tokens":30,"cache_creation_input_tokens":20}),
        ),
        reply("Continued.", "end_turn"),
    ]);
    let run = |args: &[&str]| {
        let args = [
            "--setting-sources",
            "project",
            "--trust-project-instructions",
        ]
        .into_iter()
        .chain(args.iter().copied())
        .collect::<Vec<_>>();
        let output = noa_code_in_state(Some(&server), &args, "", None, Some(&workspace.0));
        assert!(output.status.success(), "{}", text(&output).1);
        text(&output).0
    };
    let first: Value = serde_json::from_str(&run(&[
        "-p",
        "--cwd",
        cwd,
        "--output-format",
        "json",
        "--append-system-prompt",
        "Retain the custom appendix.",
        "original user request",
    ]))
    .unwrap();
    let id = first["session_id"].as_str().unwrap();
    let journal = workspace.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let prefix = std::fs::read(&journal).unwrap();
    std::fs::write(&guide, "Refreshed project guide.").unwrap();
    let output = run(&[
        "-p",
        "--cwd",
        cwd,
        "-r",
        id,
        "--output-format",
        "stream-json",
        "--verbose",
        "--system-prompt",
        "Use the replacement after compaction.",
        "--append-system-prompt",
        "Use the new appendix.",
        "/compact focus on parser tests",
    ]);
    let events = output
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(
        events
            .iter()
            .any(|event| event["subtype"] == "compact_boundary"
                && event["compact_metadata"]["trigger"] == "manual")
    );
    assert_eq!(events.last().unwrap()["local_command"], "compact");
    assert_eq!(events.last().unwrap()["session_id"], id);
    let after = std::fs::read(&journal).unwrap();
    assert!(after.starts_with(&prefix) && after.len() > prefix.len());
    let saved = noa_code_agent::Session::read(&journal).unwrap();
    assert_eq!(saved.messages.len(), 2);
    assert!(saved.config.system.contains("Refreshed project guide."));
    assert!(!saved.config.system.contains("Initial project guide."));
    assert!(
        saved
            .config
            .system
            .starts_with("Use the replacement after compaction.")
    );
    assert!(saved.config.system.ends_with("Use the new appendix."));
    assert!(!saved.config.system.contains("Retain the custom appendix."));
    assert!(saved.context.usage.is_none());
    let [_, summary] = saved.context.recorded_usage.as_slice() else {
        panic!("expected usage for the reply and summary");
    };
    assert_eq!(summary.model.as_deref(), Some(saved.config.model.as_str()));
    assert_eq!(summary.tokens.input_tokens, Some(100));
    assert_eq!(summary.tokens.output_tokens, Some(10));
    assert_eq!(summary.tokens.cache_read_input_tokens, Some(30));
    assert_eq!(summary.tokens.cache_write_input_tokens, Some(20));

    std::fs::write(&guide, "Changed again after compaction.").unwrap();
    assert_eq!(
        run(&["-p", "--cwd", cwd, "-r", id, "follow-up"]),
        "Continued.\n"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let resumed_system = requests[2]["system"].to_string();
    assert!(resumed_system.contains("Refreshed project guide."));
    assert!(resumed_system.contains("Use the replacement after compaction."));
    assert!(resumed_system.contains("Use the new appendix."));
    assert!(!resumed_system.contains("Retain the custom appendix."));
    assert!(!resumed_system.contains("Changed again after compaction."));
    assert!(requests[1]["tools"].as_array().unwrap().is_empty());
    let summarized = user_texts(&requests[1]);
    let data: Value = serde_json::from_str(&summarized[0]).unwrap();
    assert_eq!(data["focus"], "focus on parser tests");
    assert!(
        data["recent_conversation"]
            .to_string()
            .contains("Original assistant reply.")
    );
    let follow_up = user_texts(&requests[2]);
    assert_eq!(follow_up.len(), 2);
    assert!(follow_up[0].contains("Keep the parser tests."));
    assert_eq!(follow_up[1], "follow-up");
    assert!(
        !requests[2]["messages"]
            .to_string()
            .contains("original user request")
    );
}

#[test]
fn print_resume_lists_the_instruction_snapshot_saved_after_compaction() {
    use noa_code_agent::{MessageLog, Session, SessionConfig, SystemPromptUpdate};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    let path = workspace.path("resume.jsonl");
    let old = "prefix\n\n<project_instructions file=\"old-guide.md\">\nInitial guide.\n</project_instructions>suffix";
    let new = "prefix\n\n<project_instructions file=\"new-guide.md\">\nRefreshed guide.\n</project_instructions>suffix";
    let messages = [
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Question".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Answer".into())],
        },
    ];
    let mut journal = Session::save(
        &path,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            effort: "high".into(),
            permissions: "workspace-write".into(),
            compaction: true,
            system: old.into(),
            agent: None,
        },
        &messages,
        Some(&StopReason::EndTurn),
    )
    .unwrap()
    .into_journal();
    journal
        .compact(messages.len(), "Earlier exchange.".into())
        .unwrap();
    journal
        .record_instruction_refresh(new, SystemPromptUpdate::saved_instruction_range(new))
        .unwrap();
    drop(journal);
    std::fs::write(workspace.path("CLAUDE.md"), "A later edit on disk.").unwrap();

    let resume = |trust| {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
            .env("XDG_CONFIG_HOME", &workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .args([
                "-p",
                "/context all",
                "--setting-sources",
                "project",
                "--resume",
            ])
            .arg(&path)
            .stdin(Stdio::null());
        if trust {
            command.arg("--trust-project-instructions");
        }
        command.output().unwrap()
    };
    let untrusted = resume(false);
    assert!(!untrusted.status.success());
    assert!(text(&untrusted).1.contains("--trust-project-instructions"));
    let trusted = resume(true);
    let (stdout, stderr) = text(&trusted);
    assert!(trusted.status.success(), "{stderr}");
    assert!(stdout.contains("new-guide.md"), "{stdout}");
    assert!(!stdout.contains("old-guide.md"));
    assert!(!stdout.contains("CLAUDE.md"));
}

#[test]
fn disabling_the_system_prompt_snapshot_uses_the_current_launch_instructions() {
    use noa_code_agent::{Session, SessionConfig};

    let workspace = Workspace::new();
    let path = workspace.path("resume.jsonl");
    let guide = workspace.path("CLAUDE.md");
    std::fs::write(&guide, "Current project guide.").unwrap();
    let saved = "\n\n<project_instructions file=\"saved-guide.md\">\nSaved project guide.\n</project_instructions>";
    drop(
        Session::create(
            &path,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                effort: "high".into(),
                permissions: "workspace-write".into(),
                compaction: true,
                system: saved.into(),
                agent: None,
            },
        )
        .unwrap(),
    );
    let before = std::fs::read(&path).unwrap();
    let report = |mode| {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
            .env("XDG_CONFIG_HOME", &workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .args([
                "-p",
                "/context all",
                "--trust-project-instructions",
                "--setting-sources",
                "project",
                "--system-prompt-snapshot",
                mode,
                "--resume",
            ])
            .arg(&path)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stderr}");
        stdout
    };
    let recording = report("on");
    assert!(recording.contains("saved-guide.md"));
    assert!(!recording.contains("CLAUDE.md"));
    let rebuilding = report("off");
    assert!(rebuilding.contains("CLAUDE.md"));
    assert!(!rebuilding.contains("saved-guide.md"));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn command_session_start_sends_its_prompt_first_and_names_the_session() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["First answer", "Second answer"]);
    let hook = json!({"hookSpecificOutput": {
        "hookEventName": "SessionStart",
        "initialUserMessage": "Hook prompt",
        "additionalContext": "Startup context",
        "sessionTitle": "Title from hook"
    }});
    let settings = json!({"hooks": {"SessionStart": [
        {"matcher":"startup", "hooks": [
            {"type":"command", "command":format!("printf '%s' '{hook}'")},
            {"type":"command", "command":"printf '%s' 'Plain stdout context'"}
        ]}
    ]}});
    let path = workspace.path("started.jsonl");
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--output-format",
            "json",
            "--settings",
            &settings.to_string(),
            "--session",
        ])
        .arg(&path)
        .arg("Positional prompt")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["result"], "Second answer");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let first = user_texts(&requests[0]);
    assert!(first.join("\n").contains("Startup context"));
    assert!(first.join("\n").contains("Plain stdout context"));
    assert!(
        first.last().unwrap().ends_with("\n\nHook prompt"),
        "{first:?}"
    );
    assert!(!first.join("\n").contains("Positional prompt"));
    assert_eq!(
        user_texts(&requests[1]).last().unwrap(),
        "Positional prompt"
    );
    let saved = noa_code_agent::SessionResume::open(&path).unwrap();
    assert_eq!(saved.snapshot().name.as_deref(), Some("Title from hook"));
}

#[test]
fn turning_snapshot_recording_on_saves_the_prompt_at_the_first_model_request() {
    use noa_code_agent::Session;

    let workspace = Workspace::new();
    let path = workspace.path("snapshot.jsonl");
    std::fs::write(workspace.path("CLAUDE.md"), "Initial project guide.").unwrap();
    let run = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
            .env("XDG_CONFIG_HOME", &workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .args([
                "-p",
                "--trust-project-instructions",
                "--setting-sources",
                "project",
            ])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let path_name = path.to_str().unwrap();
    let first = run(&[
        "--session",
        path_name,
        "--system-prompt-snapshot",
        "off",
        "--system-prompt",
        "Do not record this prompt.",
        "first task",
    ]);
    assert!(!first.status.success());
    assert!(
        text(&first).1.contains("cannot build request"),
        "{:?}",
        text(&first)
    );
    let before = std::fs::read(&path).unwrap();
    assert!(!String::from_utf8_lossy(&before).contains("Do not record this prompt."));
    assert!(
        Session::read(&path)
            .unwrap()
            .context
            .system_prompt_unrecorded
    );
    let local = run(&[
        "--resume",
        path_name,
        "--system-prompt-snapshot",
        "on",
        "--system-prompt",
        "Do not record this local prompt.",
        "/context all",
    ]);
    assert!(local.status.success(), "{:?}", text(&local));
    assert!(text(&local).0.contains("CLAUDE.md"), "{:?}", text(&local));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let next = run(&[
        "--resume",
        path_name,
        "--system-prompt-snapshot",
        "on",
        "--system-prompt",
        "Record this prompt.",
        "second task",
    ]);
    assert!(!next.status.success());
    assert!(
        text(&next).1.contains("cannot build request"),
        "{:?}",
        text(&next)
    );
    let saved = Session::read(&path).unwrap();
    assert!(saved.config.system.starts_with("Record this prompt."));
    assert!(saved.config.system.contains("Initial project guide."));
    assert!(!saved.context.system_prompt_unrecorded);
    assert!(std::fs::read(&path).unwrap().starts_with(&before));
}
