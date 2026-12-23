use crate::support::cli::noa_code_command;
use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::terminal::run_on_terminal;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::time::{Duration, Instant};

#[test]
fn foreground_fork_creates_independent_sessions_from_a_linked_checkout() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let state = Workspace::new();
    let workspace = Workspace::new();
    workspace.init_git();
    workspace.git(&[
        "-c",
        "user.name=Noa Test",
        "-c",
        "user.email=noa@example.invalid",
        "commit",
        "--allow-empty",
        "-qm",
        "fixture",
    ]);
    let linked = workspace.path("source-tree");
    workspace.git(&[
        "worktree",
        "add",
        "-qb",
        "fixture-source",
        linked.to_str().unwrap(),
    ]);
    let original = state.path("foreground.jsonl");
    std::fs::create_dir(state.path("config")).unwrap();
    let messages = vec![
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Initial prompt".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Initial answer".into())],
        },
    ];
    drop(
        Session::save(
            &original,
            SessionConfig {
                cwd: linked.clone(),
                provider: "anthropic".into(),
                model: "claude-opus-4-6".into(),
                effort: "low".into(),
                permissions: "plan".into(),
                compaction: true,
                system: "Use the fixture.".into(),
                agent: None,
            },
            &messages,
            Some(&StopReason::EndTurn),
        )
        .unwrap(),
    );
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", state.path("config"))
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .current_dir(&linked);
        command
    };
    let output = run_on_terminal(
        command(),
        &[
            "--plain",
            "--resume",
            original.to_str().unwrap(),
            "--name",
            "fixture source",
        ],
        "/fork /color red\n/fork\n/color blue\n/exit\n",
    );
    assert!(
        output.status.success(),
        "{} {}",
        text(&output).0,
        text(&output).1
    );
    assert_eq!(
        text(&output).0.matches("Forked background session").count(),
        2
    );
    let jobs = command().args(["agents", "--json"]).output().unwrap();
    let list: Value = serde_json::from_slice(&jobs.stdout).unwrap();
    let jobs = list.as_array().unwrap();
    assert_eq!(jobs.len(), 2, "{list}");
    let mut colors = Vec::new();
    for job in jobs {
        let id = job["sessionId"].as_str().unwrap();
        let fork = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
        let deadline = Instant::now() + Duration::from_secs(5);
        let saved = loop {
            if let Ok(saved) = Session::read(&fork) {
                let status_output = command().args(["agents", "--json"]).output().unwrap();
                let statuses: Value = serde_json::from_slice(&status_output.stdout).unwrap();
                if statuses
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["sessionId"] == id && entry["status"] == "idle")
                {
                    break saved;
                }
            }
            assert!(
                Instant::now() < deadline,
                "{:?}",
                command().args(["logs", id]).output().unwrap()
            );
            std::thread::sleep(Duration::from_millis(25));
        };
        assert_eq!(job["cwd"], workspace.0.to_str().unwrap());
        assert_eq!(saved.messages, messages);
        assert_eq!(saved.config.model, "claude-opus-4-6");
        assert_eq!(saved.config.effort, "low");
        assert_eq!(saved.config.permissions, "plan");
        assert!(
            saved.config.cwd.ends_with(format!("background-{id}")),
            "{:?}",
            saved.config.cwd
        );
        assert_ne!(saved.config.cwd, linked);
        assert_eq!(saved.name.as_deref(), job["name"].as_str());
        colors.push(saved.context.color);
        let stopped = command().args(["stop", id]).output().unwrap();
        assert!(stopped.status.success(), "{}", text(&stopped).1);
    }
    colors.sort();
    assert_eq!(colors, [None, Some("red".into())]);
    let saved = Session::read(&original).unwrap();
    assert_eq!(saved.messages, messages);
    assert_eq!(saved.config.cwd, linked);
    assert_eq!(saved.context.color.as_deref(), Some("blue"));
}

#[test]
fn foreground_bg_preserves_the_extra_body_carried_by_cd() {
    let workspace = Workspace::new();
    let origin = workspace.path("origin");
    let target = workspace.path("target");
    let id = "6400a097-a7b1-43b9-af76-f490c3d7c590";
    std::fs::create_dir_all(origin.join(".claude")).unwrap();
    std::fs::create_dir(&target).unwrap();
    let payload = json!({
        "inference_geo":"us",
        "metadata":{"user_id":"fixture-cd-body-marker".repeat(44_000)}
    })
    .to_string();
    std::fs::write(
        origin.join(".claude/settings.json"),
        json!({"env":{"CLAUDE_CODE_EXTRA_BODY":payload}}).to_string(),
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&origin)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("CLAUDE_CODE_EXTRA_BODY", "invalid-shell-fixture");
        command
    };
    let started = run_on_terminal(
        command(),
        &[
            "--plain",
            "--trust-project-instructions",
            "--session-id",
            id,
        ],
        "/cd ../target\n/bg Submit this prompt\n",
    );
    let (stdout, stderr) = text(&started);
    assert!(started.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Changed working directory"), "{stdout}");
    assert!(stdout.contains("Background session"), "{stdout}");
    let job = workspace.path(&format!("noa-code/background-sessions/{id}"));
    let run = std::fs::read_to_string(job.join("current")).unwrap();
    let diagnostics = job.join(format!("run-{run}/diagnostics"));
    let deadline = Instant::now() + Duration::from_secs(5);
    let diagnostic = loop {
        let stderr = std::fs::read_to_string(&diagnostics).unwrap();
        if stderr.contains("cannot build request") || Instant::now() >= deadline {
            break stderr;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    assert!(diagnostic.contains("cannot build request"), "{diagnostic}");
    assert!(
        !diagnostic.contains("CLAUDE_CODE_EXTRA_BODY must be a JSON object"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("fixture-cd-body-marker"));
    let transcript = workspace.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    assert!(
        !std::fs::read_to_string(transcript)
            .unwrap()
            .contains("fixture-cd-body-marker")
    );
}

#[test]
fn foreground_bg_transfers_the_existing_transcript_and_can_submit_a_followup() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    for managed in [true, false] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let id = "d93409b0-99db-431e-8099-dae2726a1106";
        let transcript = if managed {
            state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"))
        } else {
            workspace.path("conversation.jsonl")
        };
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        let messages = vec![
            Message {
                role: Role::User,
                blocks: vec![Block::Text("Initial prompt".into())],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("Initial answer".into())],
            },
        ];
        let mut journal = Session::save(
            &transcript,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-opus-4-6".into(),
                effort: "medium".into(),
                permissions: "workspace-write".into(),
                compaction: true,
                system: "Use the fixture.".into(),
                agent: None,
            },
            &messages,
            Some(&StopReason::EndTurn),
        )
        .unwrap()
        .into_journal();
        let next = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 900;
        let schedules = vec![json!({
            "id":"a000f001","cron":"* * * * *","prompt":"Check the reminder","next":next,"expires":null,
        })];
        journal.record_scheduled_tasks(schedules.clone()).unwrap();
        drop(journal);
        let command = || offline_command(&state, &workspace);
        let foreground = run_on_terminal(
            command(),
            &["--plain", "--resume", transcript.to_str().unwrap()],
            "/bg /autocompact\n",
        );
        assert!(foreground.status.success(), "{}", text(&foreground).1);
        assert!(
            text(&foreground).0.contains("Background session"),
            "{foreground:?}"
        );
        let output = command().args(["agents", "--json"]).output().unwrap();
        let jobs: Value = serde_json::from_slice(&output.stdout).unwrap();
        let job = &jobs[0];
        let session_id = job["sessionId"].as_str().unwrap();
        if managed {
            assert_eq!(session_id, id);
        }
        let short_id = job["id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let logs = command().args(["logs", short_id]).output().unwrap();
            if text(&logs).0.contains("Auto-compact window") {
                break;
            }
            assert!(Instant::now() < deadline, "{logs:?}");
            std::thread::sleep(Duration::from_millis(25));
        }
        let job_dir = state.path(&format!("noa-code/background-sessions/{session_id}"));
        let run = std::fs::read_to_string(job_dir.join("current")).unwrap();
        let carried: Vec<Value> = serde_json::from_slice(
            &std::fs::read(job_dir.join(format!("run-{run}/carried-schedules"))).unwrap(),
        )
        .unwrap();
        assert_eq!(carried, schedules);
        let saved = Session::read(&transcript).unwrap();
        assert!(saved.in_use);
        assert_eq!(saved.context.scheduled_tasks, schedules);
        assert!(
            command()
                .args(["stop", short_id])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert_eq!(Session::read(&transcript).unwrap().messages, messages);
        if !managed {
            let restarted = command()
                .args(["respawn", short_id, "--trust-project-instructions"])
                .output()
                .unwrap();
            assert!(restarted.status.success(), "{}", text(&restarted).1);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !Session::read(&transcript).unwrap().in_use {
                assert!(
                    Instant::now() < deadline,
                    "{:?}",
                    command().args(["logs", short_id]).output().unwrap()
                );
                std::thread::sleep(Duration::from_millis(25));
            }
            assert!(
                command()
                    .args(["stop", short_id])
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
        assert!(
            command()
                .args(["rm", short_id])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(transcript.is_file());
    }
}

#[test]
fn background_remove_keeps_the_session_until_its_detached_bash_exits() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "13b1bcbf-eca5-4c8d-aa2e-b46a9f190ff4";
    let command = || offline_command(&state, &workspace);
    let started = command()
        .args([
            "--bg",
            "--session-id",
            id,
            "--trust-project-instructions",
            "/color green",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !noa_code_agent::Session::read(&transcript)
        .is_ok_and(|saved| saved.context.color.as_deref() == Some("green"))
    {
        assert!(Instant::now() < deadline, "worker did not save its color");
        std::thread::sleep(Duration::from_millis(25));
    }
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let generation = std::fs::read_to_string(job.join("current")).unwrap();
    let run = job.join(format!("run-{generation}"));
    let registry = run.join("bash-workers");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&registry)
        .unwrap();
    let detached = std::fs::File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(registry.join("carried-fixture"))
        .unwrap();
    let detached = FileLock::exclusive(detached).unwrap();
    let previous = job.join("run-4691e525-bad5-478c-a01f-03d78244ca71/bash-workers");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&previous)
        .unwrap();
    std::fs::hard_link(
        registry.join("carried-fixture"),
        previous.join("carried-fixture"),
    )
    .unwrap();
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);

    let pending = command().args(["rm", id]).output().unwrap();
    assert!(!pending.status.success(), "{pending:?}");
    assert!(text(&pending).1.contains("detached Bash"), "{pending:?}");
    assert!(job.is_dir());
    drop(detached);
    let removed = command().args(["rm", id]).output().unwrap();
    assert!(removed.status.success(), "{}", text(&removed).1);
    assert!(!job.exists());
    assert_eq!(
        noa_code_agent::Session::read(&transcript)
            .unwrap()
            .context
            .color
            .as_deref(),
        Some("green")
    );
}

#[test]
fn background_remove_refuses_changes_and_keeps_the_transcript_after_checkout_cleanup() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    workspace.init_git();
    workspace.git(&[
        "-c",
        "user.name=Noa Test",
        "-c",
        "user.email=noa@example.invalid",
        "commit",
        "--allow-empty",
        "-qm",
        "fixture",
    ]);
    let command = || offline_command(&state, &workspace);
    let started = command()
        .args(["--bg", "--trust-project-instructions", "/color red"])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let stdout = text(&started).0;
    let id = stdout.split_whitespace().last().unwrap();
    let jobs: Value = serde_json::from_slice(
        &command()
            .args(["agents", "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let session_id = jobs[0]["sessionId"].as_str().unwrap();
    let transcript = state.path(&format!("noa-code/sessions/{session_id}/print.jsonl"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !transcript.is_file() {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            command().args(["logs", id]).output().unwrap()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        command()
            .args(["stop", id])
            .output()
            .unwrap()
            .status
            .success()
    );
    let checkout = workspace.path(&format!(".claude/worktrees/background-{session_id}"));
    assert_eq!(
        noa_code_agent::Session::inspect(&transcript).unwrap().cwd,
        checkout
    );
    let pending = checkout.join("local-work.txt");
    std::fs::write(&pending, "keep me").unwrap();
    let declined = command().args(["rm", id]).output().unwrap();
    assert!(!declined.status.success());
    assert!(
        text(&declined).1.contains("local files or changes"),
        "{declined:?}"
    );
    assert_eq!(std::fs::read_to_string(&pending).unwrap(), "keep me");
    std::fs::remove_file(&pending).unwrap();
    let removed = command().args(["rm", id]).output().unwrap();
    assert!(removed.status.success(), "{}", text(&removed).1);
    assert!(!checkout.exists());
    assert_eq!(
        noa_code_agent::Session::inspect(&transcript).unwrap().cwd,
        workspace.0
    );
    let output = terminal_sequence(
        command(),
        &["agents", "--trust-project-instructions"],
        &[
            ("New task › ", "/continue\r"),
            ("Resume a saved session", "\r"),
            ("Resumed background session", "\x1b"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let returned = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    let rows: Vec<Value> = serde_json::from_slice(&returned.stdout).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["sessionId"], session_id);
    assert_eq!(
        noa_code_agent::Session::read(&transcript)
            .unwrap()
            .context
            .color
            .as_deref(),
        Some("red"),
    );
    let stopped = command().args(["stop", session_id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}
