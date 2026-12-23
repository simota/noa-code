use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

#[test]
fn agents_view_filters_by_the_first_prompt_of_a_renamed_saved_session() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "717ce694-5622-4ab7-acfa-bd0fb85db39b";
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let session = noa_code_agent::Session::save(
        &transcript,
        noa_code_agent::SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-opus-4-6".into(),
            effort: "medium".into(),
            permissions: "workspace-write".into(),
            compaction: true,
            system: "Search fixture".into(),
            agent: None,
        },
        &[
            noa_code_core::Message {
                role: noa_code_core::Role::User,
                blocks: vec![noa_code_core::Block::Text("Inspect QuartzBeacon".into())],
            },
            noa_code_core::Message {
                role: noa_code_core::Role::Assistant,
                blocks: vec![noa_code_core::Block::Text("Fixture reply".into())],
            },
            noa_code_core::Message {
                role: noa_code_core::Role::User,
                blocks: vec![noa_code_core::Block::Text("Check LaterCedar".into())],
            },
        ],
        Some(&noa_code_core::StopReason::EndTurn),
    )
    .unwrap();
    let mut journal = session.into_journal();
    journal.rename("Previous title").unwrap();
    journal.rename("Updated title").unwrap();
    drop(journal);
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let started = command()
        .args(["--bg", "--resume", id, "--trust-project-instructions"])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let output = terminal_sequence(
        command(),
        &["agents"],
        &[
            ("New task › ", "n:LaterCedar"),
            ("No matching background sessions", "\x15n:Updated s:stopped"),
            ("New task › n:Updated s:stopped", ""),
            ("Updated title  ·  ", "\x15n:quartzBEACON s:stopped"),
            ("New task › n:quartzBEACON s:stopped", ""),
            ("Updated title  ·  ", "\x15/exit\r"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
}

#[test]
fn agents_view_finds_linked_requests_and_urls_in_the_first_prompt() {
    use noa_code_core::{Block, Message, Role, StopReason};

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "2d05d165-5c40-4e47-9c1d-a42d737a498c";
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let text_message = |role, body: &str| Message {
        role,
        blocks: vec![Block::Text(body.into())],
    };
    let call = |id: &str, command| Block::ToolCall {
        id: id.into(),
        name: "Bash".into(),
        input: json!({"command":command}),
    };
    let result = |id: &str, content: &str, is_error| Block::ToolResult {
        call_id: id.into(),
        content: content.into(),
        parts: Vec::new(),
        is_error,
    };
    let session = noa_code_agent::Session::save(
        &transcript,
        noa_code_agent::SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-opus-4-6".into(),
            effort: "medium".into(),
            permissions: "workspace-write".into(),
            compaction: true,
            system: "Link search fixture".into(),
            agent: None,
        },
        &[
            text_message(
                Role::User,
                "Review [this page](https://docs.example/Case/10?tab=API) and https://gitlab.example/group/app/-/merge_requests/42.",
            ),
            Message {
                role: Role::Assistant,
                blocks: vec![
                    call("create", "gh pr create --draft"),
                    call("failed", "gh pr edit 99"),
                    call("echo", "echo https://github.com/team/app/pull/100"),
                ],
            },
            Message {
                role: Role::User,
                blocks: vec![
                    result("create", "https://github.com/team/app/pull/123", false),
                    result("failed", "https://github.com/team/app/pull/99", true),
                    result("echo", "https://github.com/team/app/pull/100", false),
                ],
            },
            text_message(Role::Assistant, "Draft opened."),
            text_message(Role::User, "Follow up on https://docs.example/later"),
            text_message(Role::Assistant, "Follow-up done."),
        ],
        Some(&StopReason::EndTurn),
    )
    .unwrap();
    session.into_journal().rename("Linked work").unwrap();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let started = command()
        .args(["--bg", "--resume", id, "--trust-project-instructions"])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let requests = state.path(&format!(
        "noa-code/background-sessions/{id}/pull-requests.json"
    ));
    let output = terminal_sequence(
        command(),
        &["agents", "--trust-project-instructions"],
        &[
            ("New task › ", "https://docs.example/later"),
            ("New task › https://docs.example/later", ""),
            (
                "No matching background sessions",
                "\x15https://docs.example/Case/1?tab=API",
            ),
            ("New task › https://docs.example/Case/1?tab=API", ""),
            (
                "No matching background sessions",
                "\x15https://docs.example/Case/10?tab=API",
            ),
            ("New task › https://docs.example/Case/10?tab=API", ""),
            ("Linked work  ·  ", "\x15#99"),
            ("New task › #99", ""),
            ("No matching background sessions", "\x15#100"),
            ("New task › #100", ""),
            ("No matching background sessions", "\x15#42"),
            ("New task › #42", ""),
            (
                "Linked work  ·  ",
                "\x15https://github.com/other/app/pull/123",
            ),
            ("New task › https://github.com/other/app/pull/123", ""),
            (
                "No matching background sessions",
                "\x15https://github.com/team/app/pull/123/files",
            ),
            ("New task › https://github.com/team/app/pull/123/files", ""),
            ("Linked work  ·  ", "\x15#123"),
            ("New task › #123", ""),
            ("Linked work  ·  ", "\r"),
            ("noa-code> ", "\x1a"),
            ("New task › ", "/exit\r"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    std::fs::write(
        &requests,
        json!({"urls":["https://github.com/team/app/pull/584"]}).to_string(),
    )
    .unwrap();
    std::fs::set_permissions(&requests, std::fs::Permissions::from_mode(0o600)).unwrap();
    let output = terminal_sequence(
        command(),
        &["agents"],
        &[
            ("New task › ", "#584"),
            ("New task › #584", ""),
            ("Linked work  ·  ", "\x15/exit\r"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    std::fs::write(
        &requests,
        json!({
            "urls":["https://github.com/team/app/pull/584"],
            "statuses":{
                "https://github.com/team/app/pull/584":"review-required",
                "https://github.com/team/app/pull/123":"merged",
                "https://gitlab.example/group/app/-/merge_requests/42":"checks-failed"
            }
        })
        .to_string(),
    )
    .unwrap();
    let mut panel = command();
    panel.env("FORCE_HYPERLINK", "1");
    let output = terminal_sequence(
        panel,
        &["agents"],
        &[
            ("New task › ", "s:ready"),
            ("New task › s:ready", ""),
            ("Ready for review", ""),
            ("3 PRs", "\x15"),
            ("New task › ", " "),
            ("Recent output · Linked work", ""),
            ("#123 · Merged", ""),
            ("#584 · Review required", ""),
            ("!42 · Checks failed", ""),
            ("Reply › ", "\x1b"),
            ("New task › ", "/exit\r"),
        ],
    );
    let (_, terminal) = text(&output);
    assert!(output.status.success(), "{terminal}");
    assert!(terminal.contains("\x1b]8;;https://github.com/team/app/pull/584\x1b\\"));
    assert!(
        terminal.contains("\x1b]8;;https://gitlab.example/group/app/-/merge_requests/42\x1b\\")
    );
    let listed = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    let rows: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["sessionId"], id);
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}

#[test]
fn agents_view_dispatches_an_unmatched_request_number_as_a_prompt() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let output = terminal_sequence(
        command(),
        &["agents", "--trust-project-instructions"],
        &[
            ("New task › ", "#1881"),
            ("New task › #1881", ""),
            ("No matching background sessions", "\r"),
            ("#1881  ·  ", "/exit\r"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let listed = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    let rows: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["name"], "#1881");
    let stopped = command()
        .args(["stop", rows[0]["sessionId"].as_str().unwrap()])
        .output()
        .unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}

#[test]
fn agents_view_filters_by_prompts_before_they_enter_the_transcript_and_after_respawn() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "35dc0986-0889-4a00-b131-65acbad40fef";
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"cat >/dev/null; touch attempted; exit 2"
    }]}]}})
    .to_string();
    let started = command()
        .args([
            "--bg",
            "--session-id",
            id,
            "--name",
            "Input fixture",
            "--trust-project-instructions",
            "--settings",
            &settings,
            "Review GraniteLamp",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !workspace.path("attempted").is_file() {
        assert!(Instant::now() < deadline, "prompt hook was not reached");
        std::thread::sleep(Duration::from_millis(25));
    }
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let first_run = std::fs::read_to_string(job.join("current")).unwrap();
    let verify_filter = || {
        let output = terminal_sequence(
            command(),
            &["agents"],
            &[
                ("New task › ", "n:granitelamp"),
                ("New task › n:granitelamp", ""),
                ("Input fixture  ·  ", "\x15/exit\r"),
            ],
        );
        assert!(output.status.success(), "{}", text(&output).1);
    };
    verify_filter();
    let restarted = command()
        .args(["respawn", id, "--trust-project-instructions"])
        .output()
        .unwrap();
    assert!(restarted.status.success(), "{}", text(&restarted).1);
    let restarted_run = std::fs::read_to_string(job.join("current")).unwrap();
    assert_ne!(restarted_run, first_run);
    std::fs::remove_file(job.join(format!("run-{first_run}/supervisor"))).unwrap();
    assert!(
        std::fs::read(job.join(format!("run-{restarted_run}/input")))
            .unwrap()
            .is_empty()
    );
    verify_filter();
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}

#[test]
fn agents_view_filters_by_the_main_agent_while_a_worker_starts_and_from_a_saved_session() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "af5ef980-4019-4a76-a9a4-6251df156c07";
    let saved_id = "23f9b513-26ca-4219-84ab-99d0e66be37f";
    let transcript = |id| state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    std::fs::create_dir(state.path("agents")).unwrap();
    std::fs::write(
        state.path("agents/fixture-reviewer.md"),
        "---\nname: fixture-reviewer\ndescription: Review examples.\n---\nReview examples.",
    )
    .unwrap();
    let saved_path = transcript(saved_id);
    std::fs::create_dir_all(saved_path.parent().unwrap()).unwrap();
    let mut saved = noa_code_agent::Session::save(
        &saved_path,
        noa_code_agent::SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-opus-4-6".into(),
            effort: "medium".into(),
            permissions: "workspace-write".into(),
            compaction: true,
            system: "Saved agent fixture".into(),
            agent: Some(noa_code_agent::SessionAgent {
                name: "fixture-auditor".into(),
                tools: None,
                disallowed_tools: Vec::new(),
            }),
        },
        &[],
        Some(&noa_code_core::StopReason::EndTurn),
    )
    .unwrap()
    .into_journal();
    saved.rename("Saved worker").unwrap();
    drop(saved);
    let output = command()
        .args(["--bg", "--resume", saved_id, "--trust-project-instructions"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let output = command().args(["stop", saved_id]).output().unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let saved_job = state.path(&format!("noa-code/background-sessions/{saved_id}"));
    let saved_run = std::fs::read_to_string(saved_job.join("current")).unwrap();
    let agent_record = saved_job.join(format!("run-{saved_run}/main-agent.json"));
    if agent_record.is_file() {
        std::fs::remove_file(agent_record).unwrap();
    }
    let output = command()
        .args(["--bg", "--name", "fixture-absent", "--exec", "--", "true"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let settings = json!({"hooks":{"SessionStart":[{"hooks":[{
        "type":"command",
        "command":"touch hook-started; while test -e hook-started; do sleep 0.05; done",
    }]}]}})
    .to_string();
    let output = command()
        .args([
            "--bg",
            "--session-id",
            id,
            "--name",
            "Review worker",
            "--agent",
            "fixture-reviewer",
            "--trust-project-instructions",
            "--settings",
            &settings,
            "First review",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !workspace.path("hook-started").is_file() {
        assert!(
            Instant::now() < deadline,
            "session start hook was not reached"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(!transcript(id).exists());
    let output = terminal_sequence(
        command(),
        &["agents"],
        &[
            ("New task › ", "a:fixture-absent"),
            ("No matching background sessions", "\x15a:fixture-review"),
            ("New task › a:fixture-review", ""),
            (
                "No matching background sessions",
                "\x15s:working a:Fixture-Reviewer",
            ),
            ("New task › s:working a:Fixture-Reviewer", ""),
            ("Review worker  ·  ", "\x15a:fixture-auditor s:stopped"),
            ("New task › a:fixture-auditor s:stopped", ""),
            ("Saved worker  ·  ", "\x15a: s:stopped"),
            ("New task › a: s:stopped", ""),
            ("Saved worker  ·  ", "\x15/exit\r"),
        ],
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    assert!(output.status.success(), "{}", text(&output).1);
}
