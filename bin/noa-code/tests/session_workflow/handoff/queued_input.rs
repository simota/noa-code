use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[test]
fn left_arrow_moves_queued_messages_to_the_worker_in_submission_order() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "e971c343-fc82-4999-8ce2-d05098a51e63";
    let hook = workspace.path("queue-handoff.sh");
    std::fs::write(
        hook,
        r#"input=$(cat)
printf '%s\n' "$input" >> submitted.jsonl
case "$input" in
    *hold-original*)
        while [ ! -f release ]; do sleep .02; done
        ;;
esac
"#,
    )
    .unwrap();
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"sh ./queue-handoff.sh"
    }]}]}});
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let release = workspace.path("release");
    let mut steps = VecDeque::from([
        ("Ctrl+C interrupt", "first queued\r"),
        ("Queued: first queued", "second queued\r"),
        ("Queued: second queued", "\x1b[D"),
        ("Opening agents", ""),
        ("New task › ", "/exit\r"),
    ]);
    let output = drive_terminal(
        command(),
        &[
            "--session-id",
            id,
            "--name",
            "queued handoff",
            "--settings",
            &settings.to_string(),
            "--",
            "hold-original",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            steps.pop_front();
            if marker == "Opening agents" {
                std::fs::write(&release, "").unwrap();
            }
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let deadline = Instant::now() + Duration::from_secs(5);
    let submitted = loop {
        let log = std::fs::read_to_string(workspace.path("submitted.jsonl")).unwrap();
        let submitted = log
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .map(|input| input["prompt"].clone())
            .collect::<Vec<_>>();
        if submitted.len() >= 3 || Instant::now() >= deadline {
            break submitted;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    assert_eq!(
        submitted,
        ["hold-original", "first queued", "second queued"]
    );
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let generation = std::fs::read_to_string(job.join("current")).unwrap();
    let carried: Value = serde_json::from_reader(
        std::fs::File::open(job.join(format!("run-{generation}/carried-prompts"))).unwrap(),
    )
    .unwrap();
    assert_eq!(carried, json!(["first queued", "second queued"]));
    let transcript = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    assert!(
        std::fs::read_to_string(transcript)
            .unwrap()
            .contains("\"turn_paused\":true")
    );
}

#[test]
fn left_arrow_keeps_a_queued_shell_command_in_the_foreground() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let release = workspace.path("release");
    let mut steps = VecDeque::from([
        (
            "Enter send",
            "!printf 'held-%s\\n' shell; while [ ! -f release ]; do sleep .02; done\r",
        ),
        ("held-shell", "!printf 'local-%s\\n' result\r"),
        ("Queued: !printf", "\x1b[D"),
        ("Cannot open agents", ""),
        ("local-result", "/exit\r"),
    ]);
    let output = drive_terminal(
        command(),
        &["--settings", r#"{"respondToBashCommands":false}"#],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            let end = if marker == "local-result" {
                end + terminal_prompt(&screen[end..], "Enter send")?
            } else {
                end
            };
            steps.pop_front();
            if marker == "Cannot open agents" {
                std::fs::write(&release, "").unwrap();
            }
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.find("Cannot open agents").unwrap() < screen.find("local-result").unwrap());
    let jobs = command().args(["agents", "--json"]).output().unwrap();
    assert!(jobs.status.success(), "{}", text(&jobs).1);
    assert_eq!(
        serde_json::from_slice::<Value>(&jobs.stdout).unwrap(),
        json!([])
    );
}

#[test]
fn recalling_queued_input_cancels_the_switch_to_agents() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let release = workspace.path("release");
    let mut steps = VecDeque::from([
        (
            "Enter send",
            "!printf 'held-%s\\n' shell; while [ ! -f release ]; do sleep .02; done; printf 'released-%s\\n' shell\r",
        ),
        ("held-shell", "keep this draft\r"),
        ("Queued: keep this draft", "\x1b[D"),
        ("Opening agents after this turn", "\x1b[A"),
        ("Queued input returned to the draft", ""),
        ("released-shell", "\x03/exit\r"),
    ]);
    let output = drive_terminal(
        command(),
        &["--settings", r#"{"respondToBashCommands":false}"#],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            let end = if marker == "released-shell" {
                let draft = end + terminal_prompt(&screen[end..], "› keep this draft")?;
                draft + terminal_prompt(&screen[draft..], "Enter send")?
            } else {
                end
            };
            steps.pop_front();
            if marker == "Queued input returned to the draft" {
                std::fs::write(&release, "").unwrap();
            }
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let jobs = command().args(["agents", "--json"]).output().unwrap();
    assert!(jobs.status.success(), "{}", text(&jobs).1);
    assert_eq!(
        serde_json::from_slice::<Value>(&jobs.stdout).unwrap(),
        json!([])
    );
}

#[test]
fn background_command_during_a_turn_resumes_the_turn_before_the_followup() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "a86502bf-89c2-40e9-ac53-bb069fb02b74";
    let prompt = "finish this turn before the followup";
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"cat >> submitted.json; sleep 1"
    }]}]}});
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
        command
    };
    let output = terminal_sequence_with_stdout(
        command(),
        &[
            "--session-id",
            id,
            "--settings",
            &settings.to_string(),
            "--",
            prompt,
        ],
        &[("Ctrl+C interrupt", "/background /autocompact\r")],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Background session a86502bf"), "{screen}");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = command().args(["logs", id]).output().unwrap();
        let logs = text(&output).0;
        if let Some(followup) = logs.find("Auto-compact window") {
            assert!(logs[..followup].contains("Model request failed"), "{logs}");
            break;
        }
        assert!(Instant::now() < deadline, "{logs}");
        std::thread::sleep(Duration::from_millis(25));
    }
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let transcript = std::fs::read_to_string(&path).unwrap();
    assert!(transcript.contains("\"turn_paused\":true"));
    let hook: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("submitted.json")).unwrap()).unwrap();
    assert_eq!(hook["prompt"], prompt);
}
