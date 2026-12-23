use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

#[test]
fn agents_view_model_effort_and_fast_choices_apply_to_new_dispatches() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let config = state.path("config");
    std::fs::create_dir(&config).unwrap();
    let personal = config.join("settings.json");
    let settings = r#"{"autoCompactEnabled":true}"#;
    std::fs::write(&personal, settings).unwrap();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &config)
            .env_remove("CLAUDE_CODE_DISABLE_FAST_MODE")
            .env("TERM", "xterm");
        command
    };
    let output = terminal_sequence(
        command(),
        &[
            "agents",
            "--trust-project-instructions",
            "--model",
            "claude-opus-5-5",
            "--effort",
            "high",
            "--settings",
            r#"{"fastMode":false,"permissions":{"defaultMode":"plan"}}"#,
        ],
        &[
            ("New task › ", "/model\r"),
            ("Model for new sessions", "3"),
            ("model for new sessions · sonnet", "/effort\r"),
            ("Effort for new sessions", "1"),
            ("effort for new sessions · low", "/fast\r"),
            ("Fast mode for new sessions", "1"),
            ("Fast unavailable for selected model", "/color red\r"),
            ("/color red  ·  ", "/model default\r"),
            ("model for new sessions · default", "/effort default\r"),
            ("effort for new sessions · default", ""),
            ("Fast requested", "/color blue\r"),
            ("/color blue  ·  ", "/fast off\r"),
            ("Fast off", "/color yellow\r"),
            ("/color yellow  ·  ", "/fast default\r"),
            ("fast for new sessions · default", "/color green\r"),
            ("/color green  ·  ", "\x1b"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let list = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    assert!(list.status.success(), "{}", text(&list).1);
    let sessions: Vec<Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(sessions.len(), 4, "{}", text(&output).1);
    for (color, model, effort, fast) in [
        ("red", "claude-sonnet-5-5", "low", "off"),
        ("blue", "claude-opus-5-5", "high", "on"),
        ("yellow", "claude-opus-5-5", "high", "off"),
        ("green", "claude-opus-5-5", "high", "off"),
    ] {
        let row = sessions
            .iter()
            .find(|row| row["name"] == format!("/color {color}"))
            .unwrap();
        let id = row["sessionId"].as_str().unwrap();
        let job = state.path(&format!("noa-code/background-sessions/{id}"));
        let run = std::fs::read_to_string(job.join("current")).unwrap();
        let path = job.join(format!("run-{run}/output"));
        let deadline = Instant::now() + Duration::from_secs(5);
        let result = loop {
            if let Ok(bytes) = std::fs::read(&path)
                && let Some(result) = serde_json::Deserializer::from_slice(&bytes)
                    .into_iter::<Value>()
                    .map_while(Result::ok)
                    .find(|frame| frame["type"] == "result")
            {
                break result;
            }
            assert!(Instant::now() < deadline, "no result for {row}");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(result["fast_mode_state"], fast, "{result}");
        let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
        let saved = noa_code_agent::Session::read(&transcript).unwrap();
        assert_eq!(saved.config.model, model);
        assert_eq!(saved.config.effort, effort);
        assert_eq!(saved.config.permissions, "plan");
        let stopped = command().args(["stop", id]).output().unwrap();
        assert!(stopped.status.success(), "{}", text(&stopped).1);
    }
    assert_eq!(std::fs::read_to_string(personal).unwrap(), settings);
}

#[test]
fn agents_view_renames_running_and_stopped_conversations_without_sending_a_prompt() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
        command
    };
    let view = |steps: &[(&str, &str)]| {
        terminal_sequence(
            command(),
            &["agents", "--trust-project-instructions"],
            steps,
        )
    };
    let status = || -> Value {
        let output = command()
            .args(["agents", "--json", "--all"])
            .output()
            .unwrap();
        serde_json::from_slice::<Value>(&output.stdout).unwrap()[0].clone()
    };
    let launch = command()
        .args([
            "--bg",
            "--name",
            "Initial label",
            "--trust-project-instructions",
            "/color red",
        ])
        .output()
        .unwrap();
    assert!(launch.status.success(), "{}", text(&launch).1);
    let job = status();
    let id = job["sessionId"].as_str().unwrap();
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !noa_code_agent::Session::read(&transcript)
        .is_ok_and(|saved| saved.context.color.as_deref() == Some("red"))
    {
        assert!(
            Instant::now() < deadline,
            "background session did not save its color"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let before = std::fs::read(&transcript).unwrap();
    let output = view(&[
        ("Initial label", "draft text\x1b[B\x12"),
        ("Rename › Initial label", "\x15New live name\r"),
        ("Session renamed.", ""),
        ("New task › draft text", "\x03\x1b"),
    ]);
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(status()["name"], "New live name");
    assert_eq!(status()["pid"], job["pid"]);
    assert!(std::fs::read(&transcript).unwrap().starts_with(&before));
    assert_eq!(
        noa_code_agent::Session::read(&transcript)
            .unwrap()
            .name
            .as_deref(),
        Some("New live name")
    );

    let output = terminal_sequence(
        command(),
        &["attach", "New live name"],
        &[
            ("noa-code> ", "/rename From attachment\r"),
            ("Session name: From attachment", "\x1a"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(status()["name"], "From attachment");
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);

    let output = view(&[
        ("From attachment", "\x1b[B\x12"),
        ("Rename › From attachment", "\x15  \r"),
        (
            "session name must contain visible characters",
            "\x15Saved name\r",
        ),
        ("Saved name  ·  ", "\x12"),
        ("Rename › Saved name", "\x15Discarded"),
        ("Rename › Discarded", "\x1b"),
        ("New task › ", "\x1b"),
    ]);
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(status()["name"], "Saved name");
    assert_eq!(status()["state"], "stopped");
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    assert_eq!(saved.name.as_deref(), Some("Saved name"));
    assert_eq!(saved.context.color.as_deref(), Some("red"));
    assert!(saved.messages.is_empty());

    let restarted = command()
        .args(["respawn", "Saved name", "--trust-project-instructions"])
        .output()
        .unwrap();
    assert!(restarted.status.success(), "{}", text(&restarted).1);
    assert_eq!(status()["name"], "Saved name");
    assert_eq!(status()["sessionId"], id);
    assert_eq!(status()["state"], "working");
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}

#[test]
fn agents_view_renames_a_session_while_its_prompt_hook_is_running() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "725df5d4-38d6-4907-8c38-f811020b8547";
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"cat > entered.json; while [ ! -f release ]; do sleep .02; done"
    }]}]}});
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
        command
    };
    let launch = command()
        .args([
            "--bg",
            "--session-id",
            id,
            "--name",
            "Before hook",
            "--settings",
            &settings.to_string(),
            "--trust-project-instructions",
            "run once",
        ])
        .output()
        .unwrap();
    assert!(launch.status.success(), "{}", text(&launch).1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !workspace.path("entered.json").is_file() {
        assert!(Instant::now() < deadline, "prompt hook did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = terminal_sequence(
        command(),
        &["agents"],
        &[
            ("Before hook", "\x1b[B\x12"),
            ("Rename › Before hook", "\x15During hook\r"),
            ("Session renamed.", "\x1b"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let status = command().args(["agents", "--json"]).output().unwrap();
    let rows: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(rows[0]["name"], "During hook");
    assert_eq!(rows[0]["status"], "busy");
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    assert_eq!(
        noa_code_agent::Session::read_name(&transcript)
            .unwrap()
            .as_deref(),
        Some("During hook")
    );
    std::fs::write(workspace.path("release"), "").unwrap();
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}

#[test]
fn agents_view_renames_a_session_before_a_transcript_exists() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "f465e31b-4515-41b9-857b-07ba86267f70";
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
        command
    };
    let launch = command()
        .args([
            "--bg",
            "--session-id",
            id,
            "--name",
            "Waiting",
            "--trust-project-instructions",
        ])
        .output()
        .unwrap();
    assert!(launch.status.success(), "{}", text(&launch).1);
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    assert!(!transcript.exists());
    let output = terminal_sequence(
        command(),
        &["agents"],
        &[
            ("Waiting", "\x1b[B\x12"),
            ("Rename › Waiting", "\x15New session name\r"),
            ("New session name  ·  ", "\x1b"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(!transcript.exists());
    let output = terminal_sequence(
        command(),
        &["attach", "New session name"],
        &[
            ("noa-code> ", "/color green\r"),
            ("Session color set to: green", "\x1a"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    assert_eq!(saved.name.as_deref(), Some("New session name"));
    assert!(saved.messages.is_empty());
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}

#[test]
fn agents_view_resume_lists_unlisted_repository_sessions_and_preserves_identity() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let state = Workspace::new();
    let workspace = Workspace::new();
    let other = Workspace::new();
    let local = workspace.path("src");
    std::fs::create_dir(&local).unwrap();
    workspace.init_git();
    workspace.git(&[
        "-c",
        "user.name=Noa Test",
        "-c",
        "user.email=noa@example.invalid",
        "commit",
        "--allow-empty",
        "-qm",
        "history picker",
    ]);
    let linked = state.path("linked");
    workspace.git(&["worktree", "add", "--detach", linked.to_str().unwrap()]);
    let newest = "5ce92adb-5ca2-46bb-8a6c-ec3a8e28ca87";
    let older = "a3b6dac2-43e2-49be-9f96-37886d68dbac";
    let listed = "dd7e7467-1cec-43fa-93e2-89c5b9a10e16";
    let outside = "aac74f7b-5b14-451a-86ba-3733a6d73f6d";
    let history = [Message {
        role: Role::User,
        blocks: vec![Block::Text("Original conversation context".into())],
    }];
    let fixture = |id: &str, cwd: &Path, name: &str, modified: u64| {
        let transcript = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        let mut journal = Session::save(
            &transcript,
            SessionConfig {
                cwd: cwd.to_owned(),
                provider: "anthropic".into(),
                model: "claude-opus-4-6".into(),
                effort: "medium".into(),
                permissions: "workspace-write".into(),
                compaction: true,
                system: "Session picker fixture".into(),
                agent: None,
            },
            &history,
            Some(&StopReason::EndTurn),
        )
        .unwrap()
        .into_journal();
        journal.rename(name).unwrap();
        drop(journal);
        std::fs::File::open(&transcript)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(modified))
            .unwrap();
        transcript
    };
    let transcript = fixture(newest, &linked, "Newest candidate", 200);
    fixture(older, &local, "Older candidate", 100);
    fixture(listed, &workspace.0, "Already listed conversation", 300);
    fixture(outside, &other.0, "Unrelated conversation", 400);
    std::fs::write(
        state.path(".claude.json"),
        json!({"projects":{linked.to_str().unwrap():{"hasTrustDialogAccepted":true}}}).to_string(),
    )
    .unwrap();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let jobs = || -> Vec<Value> {
        let output = command()
            .args(["agents", "--json", "--all"])
            .output()
            .unwrap();
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let started = command()
        .args(["--bg", "--trust-project-instructions", "--resume", listed])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let mut submitted = false;
    let mut selected = false;
    let output = drive_terminal(
        command(),
        &["agents", "--trust-project-instructions"],
        false,
        move |bytes| {
            if !submitted && let Some(end) = terminal_prompt(bytes, "New task › ") {
                submitted = true;
                return Some((end, "/resume\r".into()));
            }
            if !selected {
                let end = terminal_prompt(bytes, "Older candidate")?;
                selected = true;
                return Some((end, "\r".into()));
            }
            terminal_prompt(bytes, "Resumed background session").map(|end| (end, "\x1b".into()))
        },
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let (_, output) = text(&output);
    let (_, picker) = output
        .split_once("Resume a saved session")
        .expect("history picker");
    assert!(picker.contains("Resumed background session"));
    let (choices, _) = picker.split_once("noa-code / Background sessions").unwrap();
    assert!(choices.find("Newest candidate").unwrap() < choices.find("Older candidate").unwrap());
    assert!(!choices.contains("Already listed conversation"));
    assert!(!choices.contains("Unrelated conversation"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !jobs()
        .iter()
        .any(|row| row["sessionId"] == newest && row["status"] == "idle")
    {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            command().args(["logs", newest]).output().unwrap()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let rows = jobs();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .any(|row| row["sessionId"] == newest && row["name"] == "Newest candidate")
    );
    let existing = Session::read(&transcript).unwrap();
    assert_eq!(existing.messages, history);
    assert_eq!(existing.config.cwd, linked);

    for (args, prompt) in [
        (vec!["agents"], "/resume query\r"),
        (
            vec!["agents", "--cwd", workspace.0.to_str().unwrap()],
            "/continue\r",
        ),
        (vec!["agents", "--settings", "{}"], "/resume\r"),
    ] {
        let rejected = terminal_sequence(
            command(),
            &args,
            &[
                ("New task › ", prompt),
                ("isn't available in agent view", "\x03\x1b"),
            ],
        );
        assert!(rejected.status.success(), "{}", text(&rejected).1);
        assert!(!text(&rejected).1.contains("Resume a saved session"));
        assert_eq!(jobs().len(), 2);
    }
    for id in [newest, listed] {
        let stopped = command().args(["stop", id]).output().unwrap();
        assert!(stopped.status.success(), "{}", text(&stopped).1);
    }
}
