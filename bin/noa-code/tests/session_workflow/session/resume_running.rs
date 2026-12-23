use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Output;
use std::time::{Duration, Instant};

#[test]
fn interactive_resume_attaches_to_a_running_background_conversation() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let worker = "550e8400-e29b-41d4-a716-446655440001";
    let name = "Background notes";
    let server = FakeAnthropic::answering(&[
        "The worker saved the original notes.",
        "The worker continued by ID.",
        "The worker continued by name.",
        "The worker continued by path.",
        "The worker continued from terminal print mode.",
    ]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &storage.0)
            .env("NOA_TEST_TERMINAL_COLUMNS", "140")
            .env("TERM", "xterm");
        command
    };
    let launched = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            worker,
            "--name",
            name,
            "Remember the original notes.",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{:?}", text(&launched));
    let transcript = storage.path(&format!("noa-code/sessions/{worker}/print.jsonl"));
    let deadline = Instant::now() + Duration::from_secs(8);
    while !std::fs::read_to_string(&transcript)
        .is_ok_and(|history| history.contains("The worker saved the original notes."))
    {
        assert!(
            Instant::now() < deadline,
            "worker did not save its response"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let outputs = [
        (worker, "ID", "The worker continued by ID."),
        (name, "name", "The worker continued by name."),
        (
            transcript.to_str().unwrap(),
            "path",
            "The worker continued by path.",
        ),
    ]
    .map(|(target, kind, reply)| {
        drive_terminal(
            command(),
            &["--resume", target, &format!("Continue by {kind}.")],
            true,
            move |screen| Some((terminal_prompt(screen, reply)?, "/detach\r".into())),
        )
    });
    let printed = drive_terminal(
        command(),
        &[
            "-p",
            "--resume",
            worker,
            "Continue from terminal print mode.",
        ],
        true,
        |screen| {
            Some((
                terminal_prompt(screen, "The worker continued from terminal print mode.")?,
                "/detach\r".into(),
            ))
        },
    );
    let mut picked = false;
    let picker = drive_terminal(command(), &["--plain", "--resume"], true, move |screen| {
        if !picked {
            let end = terminal_prompt(screen, "Choose a session number (Enter cancels): ")?;
            picked = true;
            return Some((end, "1\n".into()));
        }
        Some((terminal_prompt(screen, "noa-code> ")?, "/detach\r".into()))
    });
    let stopped = command().args(["stop", worker]).output().unwrap();
    assert!(stopped.status.success(), "{:?}", text(&stopped));
    for output in outputs {
        assert!(output.status.success(), "{:?}", text(&output));
    }
    assert!(printed.status.success(), "{:?}", text(&printed));
    assert!(
        text(&printed)
            .1
            .contains("Sent your prompt to the background session")
    );
    assert!(picker.status.success(), "{:?}", text(&picker));
    let picker_screen = text(&picker).1;
    assert!(
        picker_screen.contains("Background notes  bg"),
        "{picker_screen}"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    for (index, kind) in ["ID", "name", "path"].into_iter().enumerate() {
        let tasks = user_texts(&requests[index + 1]).join("\n");
        assert!(tasks.contains("Remember the original notes."), "{tasks}");
        assert!(tasks.ends_with(&format!("Continue by {kind}.")), "{tasks}");
    }
    assert!(
        user_texts(&requests[4])
            .join("\n")
            .ends_with("Continue from terminal print mode.")
    );
    let saved = std::fs::read_to_string(transcript).unwrap();
    assert!(saved.contains("The worker continued by path."), "{saved}");
}

#[test]
fn resume_rejects_launch_options_redirection_and_commands_for_a_running_session() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let worker = "550e8400-e29b-41d4-a716-446655440002";
    let server = FakeAnthropic::answering(&["The worker is ready.", "The separate fork replied."]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &storage.0)
            .env("TERM", "xterm");
        command
    };
    let launched = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            worker,
            "Keep this original conversation.",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{:?}", text(&launched));
    let transcript = storage.path(&format!("noa-code/sessions/{worker}/print.jsonl"));
    let deadline = Instant::now() + Duration::from_secs(8);
    while !noa_code_agent::Session::read(&transcript)
        .is_ok_and(|saved| saved.completed_report.as_deref() == Some("The worker is ready."))
    {
        assert!(
            Instant::now() < deadline,
            "worker did not save its response"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let original = std::fs::read(&transcript).unwrap();
    let attach = format!("noa-code attach {worker}");
    let assert_refused = |output: Output, reason: &str| {
        let (stdout, stderr) = text(&output);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stdout.is_empty(), "{stdout}");
        assert!(
            stderr.contains(&attach) && stderr.contains(reason),
            "{stderr}"
        );
    };
    let detach_if_open =
        |screen: &[u8]| Some((terminal_prompt(screen, "noa-code> ")?, "/detach\r".into()));
    for flags in [
        &["--model", "sonnet"][..],
        &["--permission-mode", "plan"],
        &["--settings", "{}"],
        &["-p", "--output-format", "json"],
        &["-p", "--json-schema", r#"{"type":"object"}"#],
        &["-p", "--max-turns", "100"],
        &["-p", "--max-budget-usd", "0.02"],
    ] {
        let args = [flags, &["--resume", worker, "Do not send this prompt."]].concat();
        assert_refused(
            drive_terminal(command(), &args, true, detach_if_open),
            "Launch options cannot be applied",
        );
    }
    for prompt in ["/status", "  !printf ignored", "\u{200b}/status"] {
        assert_refused(
            drive_terminal(
                command(),
                &["--resume", worker, prompt],
                true,
                detach_if_open,
            ),
            "Your prompt was not sent",
        );
    }
    assert_refused(
        drive_terminal(
            command(),
            &["--resume", worker, "Redirected output."],
            false,
            detach_if_open,
        ),
        "requires terminal input and output",
    );
    assert_refused(
        command()
            .args(["-p", "--resume", worker, "Redirected run."])
            .output()
            .unwrap(),
        "requires terminal input and output",
    );
    let mut disabled = command();
    disabled.env("CLAUDE_CODE_DISABLE_AGENT_VIEW", "1");
    assert_refused(
        drive_terminal(
            disabled,
            &["--resume", worker, "Agent view disabled."],
            true,
            detach_if_open,
        ),
        "Agent view is disabled",
    );
    assert_eq!(server.requests().len(), 1);
    let fork = command()
        .args([
            "-p",
            "--resume",
            worker,
            "--fork-session",
            "Continue only in the fork.",
        ])
        .output()
        .unwrap();
    let after_fork = std::fs::read(transcript).unwrap();
    let stopped = command().args(["stop", worker]).output().unwrap();
    assert!(stopped.status.success(), "{:?}", text(&stopped));
    assert!(fork.status.success(), "{:?}", text(&fork));
    assert!(text(&fork).0.contains("The separate fork replied."));
    assert_eq!(after_fork, original);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let tasks = user_texts(&requests[1]);
    assert_eq!(tasks.len(), 2, "{tasks:?}");
    assert!(tasks[0].ends_with("Keep this original conversation."));
    assert_eq!(tasks[1], "Continue only in the fork.");
}

#[test]
fn resume_does_not_send_a_launch_prompt_while_a_running_session_awaits_an_answer() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let worker = "550e8400-e29b-41d4-a716-446655440003";
    let server = FakeAnthropic::serving(vec![tool_batch([(
        "background-question",
        "AskUserQuestion",
        json!({"questions":[{
            "question":"Which fixture should the worker keep?",
            "header":"Fixture",
            "multiSelect":false,
            "options":[
                {"label":"Text","description":"Keep the text"},
                {"label":"Notes","description":"Keep the notes"}
            ]
        }]}),
    )])]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &storage.0)
            .env("TERM", "xterm");
        command
    };
    let launched = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            worker,
            "--tools=AskUserQuestion",
            "Ask which fixture to keep.",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{:?}", text(&launched));
    let status = || {
        let output = command().args(["agents", "--json"]).output().unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let jobs: Value = serde_json::from_slice(&output.stdout).unwrap();
        jobs[0]["waitingFor"].clone()
    };
    let deadline = Instant::now() + Duration::from_secs(8);
    while status() != "input needed" {
        assert!(Instant::now() < deadline, "worker did not ask its question");
        std::thread::sleep(Duration::from_millis(25));
    }
    let detach = |screen: &[u8]| Some((terminal_prompt(screen, "Question 1 of 1")?, "\x1a".into()));
    let refused = drive_terminal(
        command(),
        &["--resume", worker, "Send another turn."],
        true,
        detach,
    );
    let attached = drive_terminal(command(), &["--resume", worker], true, detach);
    let still_waiting = status();
    let stopped = command().args(["stop", worker]).output().unwrap();
    assert!(stopped.status.success(), "{:?}", text(&stopped));
    let refusal = text(&refused).1;
    assert_eq!(refused.status.code(), Some(1), "{refusal}");
    assert!(
        refusal.contains("waiting for your answer to a question"),
        "{refusal}"
    );
    assert!(
        refusal.contains(&format!("noa-code attach {worker}")),
        "{refusal}"
    );
    assert!(attached.status.success(), "{:?}", text(&attached));
    assert!(
        text(&attached)
            .1
            .contains("Which fixture should the worker keep?")
    );
    assert_eq!(still_waiting, "input needed");
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn resume_inside_a_session_hands_off_the_foreground_conversation_and_attaches() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let foreground = "550e8400-e29b-41d4-a716-446655440020";
    let worker = "550e8400-e29b-41d4-a716-446655440021";
    let server = FakeAnthropic::answering(&[
        "The target session is ready.",
        "The foreground notes are saved.",
        "Replied from the target session.",
    ]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &storage.0)
            .env("NOA_TEST_TERMINAL_COLUMNS", "140")
            .env("TERM", "xterm");
        command
    };
    let run = |args: &[&str]| command().args(args).output().unwrap();
    let started = run(&[
        "--bg",
        "--trust-project-instructions",
        "--session-id",
        worker,
        "--name",
        "Running review",
        "Remember the target notes.",
    ]);
    assert!(started.status.success(), "{:?}", text(&started));
    let deadline = Instant::now() + Duration::from_secs(8);
    let target = storage.path(&format!("noa-code/sessions/{worker}/print.jsonl"));
    while !std::fs::read_to_string(&target)
        .is_ok_and(|saved| saved.contains("The target session is ready."))
    {
        assert!(
            Instant::now() < deadline,
            "the target session did not persist its reply"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let mut steps = [
        ("The foreground notes are saved.", ""),
        ("Enter send", "/resume Running review\r"),
        ("noa-code> ", "Continue only the target session.\r"),
        ("Replied from the target session.", ""),
        ("noa-code> ", "/resume Foreground notes\r"),
        ("noa-code attach", "/detach\r"),
    ]
    .into_iter()
    .peekable();
    let switched = drive_terminal(
        command(),
        &[
            "--trust-project-instructions",
            "--session-id",
            foreground,
            "--name",
            "Foreground notes",
            "Remember the foreground notes.",
        ],
        true,
        move |screen| {
            if let Some(end) = terminal_prompt(screen, "Cannot open session:") {
                return Some((end, "\x04\x04".into()));
            }
            let mut consumed = 0;
            while let Some((label, input)) = steps.peek().copied() {
                consumed += terminal_prompt(&screen[consumed..], label)?;
                steps.next();
                if !input.is_empty() {
                    return Some((consumed, input.into()));
                }
            }
            None
        },
    );
    let jobs = run(&["agents", "--json"]);
    let _ = run(&["stop", foreground]);
    let _ = run(&["stop", worker]);
    let screen = text(&switched).1;
    assert!(switched.status.success(), "{screen}");
    assert!(screen.contains("Opening \"Running review\""), "{screen}");
    assert!(
        screen.contains(&format!("noa-code attach {foreground}")),
        "{screen}"
    );
    let jobs: Value = serde_json::from_slice(&jobs.stdout).unwrap();
    for (id, name) in [(foreground, "Foreground notes"), (worker, "Running review")] {
        assert!(
            jobs.as_array()
                .unwrap()
                .iter()
                .any(|job| job["sessionId"] == id && job["name"] == name),
            "{jobs}"
        );
    }
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let tasks = user_texts(&requests[2]).join("\n");
    assert!(tasks.contains("Remember the target notes."), "{tasks}");
    assert!(
        tasks.ends_with("Continue only the target session."),
        "{tasks}"
    );
    let source = storage.path(&format!("noa-code/sessions/{foreground}/interactive.jsonl"));
    let messages = std::fs::read_to_string(source).unwrap();
    assert!(messages.contains("The foreground notes are saved."));
    assert!(!messages.contains("Continue only the target session."));
}

#[test]
fn interactive_resume_finds_a_background_conversation_with_a_custom_transcript() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let transcript = workspace.path("custom.jsonl");
    let name = "Custom background conversation";
    let body = r#"{"input_tokens":100}"#;
    let server = FakeAnthropic::serving(vec![
        reply("Ready for handoff.", "end_turn"),
        format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        ),
        reply("The original worker replied.", "end_turn"),
    ]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("NOA_TEST_TERMINAL_COLUMNS", "140")
            .env("TERM", "xterm");
        command
    };
    let foreground = terminal_sequence_with_stdout(
        command(),
        &[
            "--trust-project-instructions",
            "--session",
            transcript.to_str().unwrap(),
            "--name",
            name,
            "Remember the foreground conversation.",
        ],
        &[("Ready for handoff.", ""), ("Enter send", "/bg\r")],
        true,
    );
    assert!(foreground.status.success(), "{:?}", text(&foreground));
    let jobs = command().args(["agents", "--json"]).output().unwrap();
    let jobs: Value = serde_json::from_slice(&jobs.stdout).unwrap();
    let worker = jobs[0]["sessionId"].as_str().unwrap();
    assert!(!state.path(&format!("noa-code/sessions/{worker}")).exists());
    let output = terminal_sequence_with_stdout(
        command(),
        &["--resume", worker, "Follow up after handoff."],
        &[("The original worker replied.", "/detach\r")],
        true,
    );
    let mut picked = false;
    let picker = drive_terminal(command(), &["--plain", "--resume"], true, move |screen| {
        if !picked {
            let end = terminal_prompt(screen, "Choose a session number (Enter cancels): ")?;
            picked = true;
            return Some((end, "1\n".into()));
        }
        Some((terminal_prompt(screen, "noa-code> ")?, "/detach\r".into()))
    });
    let stopped = command().args(["stop", worker]).output().unwrap();
    assert!(stopped.status.success(), "{:?}", text(&stopped));
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(picker.status.success(), "{:?}", text(&picker));
    let picker_screen = text(&picker).1;
    assert!(
        picker_screen.contains("Custom background conversation  bg"),
        "{picker_screen}"
    );
    let requests: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|request| request["stream"] == true)
        .collect();
    assert_eq!(requests.len(), 2);
    let tasks = user_texts(&requests[1]).join("\n");
    assert!(
        tasks.contains("Remember the foreground conversation."),
        "{tasks}"
    );
    assert!(tasks.ends_with("Follow up after handoff."), "{tasks}");
    let saved = std::fs::read_to_string(transcript).unwrap();
    assert!(saved.contains("The original worker replied."), "{saved}");
}
