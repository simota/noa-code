use crate::support::cli::noa_code_command;
use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::renderer_fixtures::with_clipboard_fixture;
use crate::support::session_fixtures::wait_for_finished_shell;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

#[test]
fn agents_view_dispatches_previews_replies_and_returns_after_attaching() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
        command
    };
    let output = terminal_sequence(
        command(),
        &["agents", "--trust-project-instructions", "--effort", "low"],
        &[
            ("New task › ", "/autocompact\r"),
            ("/autocompact  ·  ", "\x1b[B \x14"),
            ("Auto-compact window", "/color red\r"),
            ("Session color set to: red", "\x1b[C"),
            ("noa-code> ", "\x1b[D"),
            ("Recent output · /autocompact", "\x1b"),
            ("New task › ", "\x1b"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let statuses = || -> Value {
        serde_json::from_slice(
            &command()
                .args(["agents", "--json", "--all"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
    };
    let list = statuses();
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    let id = list[0]["sessionId"].as_str().unwrap();
    assert_eq!(list[0]["status"], "idle");
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    assert_eq!(saved.context.color.as_deref(), Some("red"));
    assert_eq!(saved.config.effort, "low");
    assert!(
        state
            .path(&format!("noa-code/background-sessions/{id}/pinned"))
            .is_file()
    );

    let output = terminal_sequence(
        command(),
        &["agents", "--trust-project-instructions"],
        &[
            ("New task › ", "n:/autocompact"),
            ("n:/autocompact", "\x03\x1b[B\x18"),
            ("Stopped · Ctrl+X again to remove", "\x1b"),
            ("Removal canceled.", "\x1b"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(statuses()[0]["state"], "stopped");
}

#[test]
fn agents_view_dispatches_and_delivers_clipboard_images_through_peek_and_restart() {
    use noa_code_core::Block;

    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = || diff_panel_command(&workspace, &state);
    let mut dispatch = command();
    let image = with_clipboard_fixture(&mut dispatch, &state);
    let launched = terminal_sequence_with_stdout(
        dispatch,
        &[
            "agents",
            "--trust-project-instructions",
            "--model",
            "sonnet",
        ],
        &[
            ("New task › ", "Inspect \x16"),
            ("Inspect [Image #1]", " first\r"),
            ("Background session ", "\x1b"),
        ],
        true,
    );
    assert!(launched.status.success(), "{}", text(&launched).1);
    let list = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    assert!(list.status.success(), "{}", text(&list).1);
    let rows: Vec<Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let id = rows[0]["sessionId"].as_str().unwrap();
    assert_eq!(rows[0]["kind"], "background");
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let generation = || std::fs::read_to_string(job.join("current")).unwrap();
    let wait_for_prompts = |count| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(saved) = noa_code_agent::Session::read(&transcript) {
                let prompts: Vec<_> = saved
                    .messages
                    .into_iter()
                    .filter(|message| message.has_user_input())
                    .collect();
                if prompts.len() >= count {
                    break prompts;
                }
            }
            assert!(
                Instant::now() < deadline,
                "worker did not save {count} prompts"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let send_peek = |prefix: &str, tail: &str, notice: &str| {
        let mut peek = command();
        with_clipboard_fixture(&mut peek, &state);
        let input = format!("{prefix}\x16");
        let label = format!("{prefix}[Image #1]");
        let next = format!("{tail}\r");
        let output = terminal_sequence_with_stdout(
            peek,
            &["agents", "--trust-project-instructions"],
            &[
                ("New task › ", "\x1b[B "),
                ("Reply › ", &input),
                (&label, &next),
                (notice, "\x1b"),
                ("New task › ", "\x1b"),
            ],
            true,
        );
        assert!(output.status.success(), "{}", text(&output).1);
    };
    let stop = || {
        let stopped = command().args(["stop", id]).output().unwrap();
        assert!(stopped.status.success(), "{}", text(&stopped).1);
    };

    wait_for_prompts(1);
    let first_run = generation();
    send_peek("Working reply ", " second", "Reply sent.");
    wait_for_prompts(2);
    assert_eq!(generation(), first_run);
    stop();

    let locked = noa_code_agent::SessionResume::open(&transcript).unwrap();
    send_peek(
        "Deferred reply ",
        " third",
        "Reply saved for the next start.",
    );
    assert_eq!(generation(), first_run);
    let mode = std::fs::metadata(job.join("pending-replies.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    drop(locked);

    send_peek("Restart reply ", " fourth", "Reply sent.");
    assert_ne!(generation(), first_run);
    let prompts = wait_for_prompts(4);
    stop();
    assert_eq!(prompts.len(), 4);
    let expected = [
        ("Inspect ", " first"),
        ("Working reply ", " second"),
        ("Deferred reply ", " third"),
        ("Restart reply ", " fourth"),
    ];
    for (prompt, (leading, trailing)) in prompts.iter().zip(expected) {
        let blocks = &prompt.blocks;
        assert!(matches!(&blocks[blocks.len() - 3], Block::Text(text) if text.ends_with(leading)));
        assert_eq!(blocks[blocks.len() - 2], Block::Image(image.clone()));
        assert_eq!(blocks[blocks.len() - 1], Block::Text(trailing.into()));
    }
}

#[test]
fn agents_view_replays_a_locked_peek_reply_in_the_same_stopped_conversation() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "3a395288-eb2e-4f06-abd3-b09f86571a87";
    let held = "Saved peek reply while the conversation is in use";
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let launched = command()
        .args([
            "--bg",
            "--safe-mode",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--name",
            "Saved peek",
            "/color red",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{}", text(&launched).1);
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let generation = || std::fs::read_to_string(job.join("current")).unwrap();
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let color = |expected: &str| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !noa_code_agent::Session::read(&transcript)
            .is_ok_and(|saved| saved.context.color.as_deref() == Some(expected))
        {
            assert!(Instant::now() < deadline, "worker did not save {expected}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let stop = || {
        let stopped = command().args(["stop", id]).output().unwrap();
        assert!(stopped.status.success(), "{}", text(&stopped).1);
    };
    let send_peek = |input: &str, notice: &str| {
        terminal_sequence(
            command(),
            &["agents", "--trust-project-instructions"],
            &[
                ("New task › ", "\x1b[B "),
                ("Reply › ", input),
                (notice, "\x1b"),
                ("New task › ", "\x1b"),
            ],
        )
    };
    color("red");
    stop();
    let original = std::fs::read(&transcript).unwrap();
    let previous = generation();
    let lock = noa_code_agent::SessionResume::open(&transcript).unwrap();
    let reply = send_peek(&format!("{held}\r"), "Reply saved for the next start.");
    assert!(reply.status.success(), "{}", text(&reply).1);
    assert_eq!(generation(), previous);
    drop(lock);

    let reply = send_peek("/color blue\r", "Reply sent.");
    assert!(reply.status.success(), "{}", text(&reply).1);
    color("blue");
    let resumed = generation();
    assert_ne!(resumed, previous);
    let run = job.join(format!("run-{resumed}"));
    let logs = std::fs::read_to_string(run.join("output")).unwrap();
    let replies: Vec<Value> = logs
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|value| value["isReplay"] == true)
        .collect();
    let inputs: Vec<&str> = replies
        .iter()
        .filter_map(|frame| frame["message"]["content"].as_str())
        .collect();
    assert_eq!(inputs, [held, "/color blue"], "{logs}");
    let restrictions: Value =
        serde_json::from_slice(&std::fs::read(run.join("launch-restrictions.json")).unwrap())
            .unwrap();
    assert_eq!(restrictions["safe"], true);
    assert!(std::fs::read(&transcript).unwrap().starts_with(&original));
    stop();

    let reply = send_peek("/color green\r", "Reply sent.");
    assert!(reply.status.success(), "{}", text(&reply).1);
    color("green");
    let input = std::fs::read_to_string(job.join(format!("run-{}/input", generation()))).unwrap();
    assert!(!input.contains(held), "{input}");
    let output = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["sessionId"], id);
    stop();
}

#[test]
fn agents_view_control_enter_starts_and_opens_the_new_session() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let original = "be860c79-d741-491c-afea-925130e95cae";
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "foot");
        command
    };
    let started = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            original,
            "--name",
            "/autocompact",
            "/color green",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let read = |id| {
        noa_code_agent::Session::read(&state.path(&format!("noa-code/sessions/{id}/print.jsonl")))
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while !read(original).is_ok_and(|saved| saved.context.color.as_deref() == Some("green")) {
        assert!(
            Instant::now() < deadline,
            "the first session did not save its color"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let output = terminal_sequence(
        command(),
        &["agents", "--trust-project-instructions", "--effort", "low"],
        &[
            ("New task › ", "?"),
            ("Ctrl+Enter start and open", "/autocompact\x1b[13;5u"),
            ("noa-code> ", "/color red\r"),
            ("Session color set to: red", "\x1b[D"),
            ("New task › ", " "),
            ("Recent output · /autocompact", "\x1b"),
            ("New task › ", "\x1b"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let list = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    let sessions: Vec<Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(sessions.len(), 2, "{sessions:?}");
    let created = sessions
        .iter()
        .map(|row| row["sessionId"].as_str().unwrap())
        .find(|id| *id != original)
        .unwrap();
    let saved = read(created).unwrap();
    assert_eq!(saved.config.effort, "low");
    assert_eq!(saved.context.color.as_deref(), Some("red"));
    assert_eq!(
        read(original).unwrap().context.color.as_deref(),
        Some("green")
    );
    for id in [original, created] {
        let stopped = command().args(["stop", id]).output().unwrap();
        assert!(stopped.status.success(), "{}", text(&stopped).1);
    }
}

#[test]
fn agents_view_control_enter_opens_the_new_shell_job() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    let output = terminal_sequence(
        command(),
        &["agents"],
        &[
            ("New task › ", "!printf 'shell-%s' attached\x1b[13;5u"),
            ("Ctrl+Z to detach", ""),
            ("shell-attached", "\x1a"),
            ("New task › ", "\x1b"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let job = wait_for_finished_shell(command);
    assert_eq!(job["kind"], "shell");
}

#[test]
fn agents_view_control_enter_keeps_the_draft_when_launch_is_declined() {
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
        &["agents"],
        &[
            ("New task › ", "draft stays\x1b[13;5u"),
            ("for this background session? [y/N] ", "n\n"),
            ("Could not start session.", ""),
            ("New task › draft stays", "\x03\x03"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let list = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&list.stdout).unwrap(),
        json!([])
    );
}
