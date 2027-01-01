use crate::support::cli::noa_code_command;
use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::session_fixtures::wait_for_finished_shell;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[test]
fn background_launch_survives_its_terminal_and_accepts_an_attached_followup() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = || offline_command(&state, &workspace);
    let output = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--name",
            "fixture review",
            "/autocompact",
        ])
        .output()
        .unwrap();
    let (started, error) = text(&output);
    assert!(output.status.success(), "{error}");
    let id = started.split_whitespace().last().unwrap();
    assert_eq!(id.len(), 8);

    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        let output = command().args(["agents", "--json"]).output().unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        let status: Value = serde_json::from_slice(&output.stdout).unwrap();
        let logs = command().args(["logs", "fixture review"]).output().unwrap();
        if status[0]["status"] == "idle" && text(&logs).0.contains("Auto-compact window") {
            break status;
        }
        assert!(Instant::now() < deadline, "{status}, {logs:?}");
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(status[0]["id"], id);
    assert_eq!(status[0]["cwd"], workspace.0.to_str().unwrap());

    let output = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "/color red\r"),
            ("Session color set to: red", "\x1b[D"),
            ("Background sessions", "\x1b"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let logs = command().args(["logs", id]).output().unwrap();
    assert!(
        text(&logs).0.contains("Session color set to: red"),
        "{logs:?}"
    );

    assert!(
        command()
            .args(["stop", id])
            .output()
            .unwrap()
            .status
            .success()
    );
    let output = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    let finished: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(finished[0]["state"], "stopped");
    assert_eq!(finished[0]["sessionId"], status[0]["sessionId"]);
    let session_id = status[0]["sessionId"].as_str().unwrap();
    let transcript = state.path(&format!("noa-code/sessions/{session_id}/print.jsonl"));
    assert_eq!(
        noa_code_agent::Session::read(&transcript)
            .unwrap()
            .context
            .color
            .as_deref(),
        Some("red")
    );
    let output = command()
        .args(["respawn", id, "--trust-project-instructions"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let active: Value = serde_json::from_slice(
        &command()
            .args(["agents", "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(active[0]["sessionId"], session_id);
    assert_ne!(active[0]["pid"], status[0]["pid"]);
    let copy = command()
        .args([
            "--bg",
            "--resume",
            session_id,
            "--trust-project-instructions",
            "/autocompact",
        ])
        .output()
        .unwrap();
    assert!(copy.status.success(), "{}", text(&copy).1);
    let active: Value = serde_json::from_slice(
        &command()
            .args(["agents", "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(active.as_array().unwrap().len(), 2);
    let copy = active
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["sessionId"] != session_id)
        .unwrap();
    assert!(
        command()
            .args(["stop", copy["id"].as_str().unwrap()])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        command()
            .args(["stop", id])
            .output()
            .unwrap()
            .status
            .success()
    );
    let output = command()
        .args([
            "--bg",
            "--resume",
            session_id,
            "--trust-project-instructions",
            "/autocompact",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(text(&output).0.trim(), format!("Background session {id}"));
    assert!(
        command()
            .args(["stop", id])
            .output()
            .unwrap()
            .status
            .success()
    );
    let output = command().args(["rm", id]).output().unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(transcript.is_file());
    let remaining: Value = serde_json::from_slice(
        &command()
            .args(["agents", "--json", "--all"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(
        remaining
            .as_array()
            .unwrap()
            .iter()
            .all(|job| job["sessionId"] != session_id)
    );
}

#[test]
fn nonblocking_stdout_keeps_the_terminal_ui_and_delivers_output_before_exit() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = |value: &str| {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("TERM", "xterm")
            .env("CLAUDE_CODE_NONBLOCKING_STDOUT", value)
            .current_dir(&workspace.0);
        command
    };
    for value in ["1", "0"] {
        let version = terminal_sequence_with_stdout(command(value), &["--version"], &[], true);
        let screen = text(&version).1;
        assert!(version.status.success(), "{screen}");
        assert!(screen.contains(env!("CARGO_PKG_VERSION")), "{screen}");

        let conversation =
            terminal_sequence_with_stdout(command(value), &[], &[("Enter send", "/exit\r")], true);
        let screen = text(&conversation).1;
        assert!(conversation.status.success(), "{screen}");
        assert!(screen.contains("Enter send"), "{screen}");
    }
}

#[test]
fn standalone_background_shell_uses_a_pty_and_survives_launch_terminal() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    let started = terminal_sequence(
        command(),
        &[
            "--bg",
            "--exec",
            "--name",
            "terminal fixture",
            "--",
            r#"test -t 0 && test -t 1 || exit 3; printf 'Ready in %s: ' "$PWD"; IFS= read -r response; printf '\nResult:%s\n' "$response""#,
        ],
        &[],
    );
    assert!(started.status.success(), "{}", text(&started).1);
    let stdout = text(&started).0;
    let id = stdout.split_whitespace().last().unwrap();
    let attachment = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("Ready in ", "reply through the terminal\r"),
            ("Result:reply through the terminal", "\x1a"),
        ],
    );
    assert!(attachment.status.success(), "{}", text(&attachment).1);
    let output = command().args(["logs", id]).output().unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains(workspace.0.to_str().unwrap()), "{stdout}");
    assert!(
        stdout.contains("Result:reply through the terminal"),
        "{stdout}"
    );
    let job = wait_for_finished_shell(command);
    assert_eq!(job["id"], id);
    assert_eq!(job["kind"], "shell");
    assert!(!state.path("noa-code/sessions").exists());
    let lookup = state.path(&format!(
        "noa-code/background-sessions/{}",
        job["sessionId"].as_str().unwrap()
    ));
    let generation = std::fs::read_to_string(lookup.join("current")).unwrap();
    std::fs::File::options()
        .write(true)
        .open(lookup.join(format!("run-{generation}/exit")))
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(301)),
        )
        .unwrap();
    let status = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&status.stdout).unwrap(),
        json!([])
    );
    assert!(!lookup.exists());
}

#[test]
fn respawn_checks_the_saved_session_before_it_stops_the_running_worker() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "5cf9d6e1-3c2b-4f0e-9f62-a2c8a5cf6a11";
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let launch = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--name",
            "Early session",
        ])
        .output()
        .unwrap();
    assert!(launch.status.success(), "{}", text(&launch).1);
    let active = || -> Value {
        let output = command().args(["agents", "--json"]).output().unwrap();
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while active()[0]["status"] != "idle" {
        assert!(Instant::now() < deadline, "{}", active());
        std::thread::sleep(Duration::from_millis(20));
    }
    let before = active();
    let storage = state.path(&format!("noa-code/sessions/{id}"));
    std::fs::create_dir_all(&storage).unwrap();
    std::os::unix::fs::symlink("missing-transcript", storage.join("print.jsonl")).unwrap();
    let refused = command()
        .args(["respawn", id, "--trust-project-instructions"])
        .output()
        .unwrap();
    assert!(!refused.status.success(), "{}", text(&refused).0);
    assert_eq!(active()[0]["pid"], before[0]["pid"]);

    std::fs::create_dir(state.path("settings.json")).unwrap();
    let attached = terminal_sequence(
        command(),
        &["attach", id],
        &[("noa-code> ", "/quit\r"), ("New task › ", "\x1b")],
    );
    let screen = text(&attached).1;
    assert!(attached.status.success(), "{screen}");
    assert!(
        screen.contains("Cannot load the session's settings; using defaults: "),
        "{screen}"
    );
    std::fs::remove_dir(state.path("settings.json")).unwrap();
    assert_eq!(active()[0]["pid"], before[0]["pid"]);

    let stopped = terminal_sequence(
        command(),
        &["agents", "--trust-project-instructions"],
        &[
            ("New task › ", "\x1b[B"),
            ("›   Idle", " "),
            ("Reply › ", "/stop\r"),
            ("Session stopped.", "\x1b"),
            ("New task › ", "/exit\r"),
        ],
    );
    let screen = text(&stopped).1;
    assert!(stopped.status.success(), "{screen}");
    assert!(!screen.contains("Reply sent."), "{screen}");
    assert_eq!(active(), json!([]));
}
