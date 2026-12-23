use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::renderer_fixtures::save_focus_fixture;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;

#[test]
fn terminal_focus_shows_the_latest_exchange_and_persists_across_launches() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let path = state.path("focus.jsonl");
    save_focus_fixture(&path, &workspace);
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm");
        command
    };
    let args = [
        "--trust-project-instructions",
        "--resume",
        path.to_str().unwrap(),
    ];
    let result = terminal_sequence_with_stdout(
        command(),
        &args,
        &[
            ("Enter send", "/focus\r"),
            ("Latest final answer", "/exit\r"),
        ],
        true,
    );
    let screen = text(&result).1;
    assert!(result.status.success(), "{screen}");
    assert!(screen.contains("Latest prompt"), "{screen}");
    assert!(screen.contains("1 tool call · +3 −2"), "{screen}");
    assert!(screen.contains("Latest final answer"), "{screen}");
    for hidden in ["Earlier answer", "Latest working note", "Raw tool output"] {
        assert!(!screen.contains(hidden), "{screen}");
    }
    let mut switched = false;
    let restarted = drive_terminal(command(), &args, true, move |screen| {
        if !switched {
            let end = terminal_prompt(screen, "Latest final answer")?;
            switched = true;
            return Some((end, "/focus\r".into()));
        }
        let end = terminal_prompt(screen, "Focus view off")?;
        let prompt = terminal_prompt(&screen[end..], "Enter send")?;
        Some((end + prompt, "/exit\r".into()))
    });
    let screen = text(&restarted).1;
    assert!(restarted.status.success(), "{screen}");
    assert!(screen.contains("Latest final answer"), "{screen}");
    let classic =
        terminal_sequence_with_stdout(command(), &args, &[("Enter send", "/exit\r")], true);
    assert!(!text(&classic).1.contains("\x1b[?1049h"));

    let mut configured = args.to_vec();
    configured.extend(["--settings", r#"{"viewMode":"focus"}"#]);
    let focused = terminal_sequence_with_stdout(
        command(),
        &configured,
        &[
            ("Latest final answer", "\x0f"),
            ("Ctrl+O back", "q"),
            ("Focus ·", "/exit\r"),
        ],
        true,
    );
    let screen = text(&focused).1;
    assert!(focused.status.success(), "{screen}");
    assert!(screen.contains("Latest working note"), "{screen}");
    assert!(screen.contains("Raw tool output"), "{screen}");
    configured.push("--verbose");
    let verbose =
        terminal_sequence_with_stdout(command(), &configured, &[("Enter send", "/exit\r")], true);
    assert!(!text(&verbose).1.contains("\x1b[?1049h"));
}

#[test]
fn attached_terminal_focus_switches_locally_while_the_worker_is_busy() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "dbf74dcc-d744-4a00-a862-26a79da47035";
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    save_focus_fixture(&transcript, &workspace);
    let hooks = hook_completing_during_edit(&workspace);
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm");
        command
    };
    let started = command()
        .args([
            "--bg",
            "--resume",
            id,
            "--name",
            "Attached focus fixture",
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "Hold the focus attachment",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);

    let attach = ["attach", id];
    let focused = terminal_sequence_with_stdout(
        command(),
        &attach,
        &[
            ("noa-code> ", "/focus\r"),
            ("Latest final answer", "/tui\r"),
            ("Terminal renderer: fullscreen", "/status\r"),
            ("Session kind  background job · attached", "\x1a"),
        ],
        true,
    );
    let screen = text(&focused).1;
    assert!(focused.status.success(), "{screen}");
    let start = screen.find("Focus ·").unwrap();
    assert!(screen[start..].contains("Latest prompt"), "{screen}");
    assert!(screen[start..].contains("1 tool call · +3 −2"), "{screen}");
    assert!(!screen[start..].contains("Raw tool output"), "{screen}");
    assert!(!screen.contains("Message queued."), "{screen}");

    let verbose = terminal_sequence_with_stdout(
        command(),
        &["attach", id, "--verbose"],
        &[("noa-code> ", "\x1a")],
        true,
    );
    let screen = text(&verbose).1;
    assert!(verbose.status.success(), "{screen}");
    assert!(!screen.contains("Focus ·"), "{screen}");

    let reattached = terminal_sequence_with_stdout(
        command(),
        &attach,
        &[
            ("Latest final answer", "\x0f"),
            ("Ctrl+O back", "q"),
            ("Focus ·", "/focus\r"),
            ("Focus view off", "\x1a"),
        ],
        true,
    );
    let screen = text(&reattached).1;
    assert!(reattached.status.success(), "{screen}");
    assert!(screen.contains("Raw tool output"), "{screen}");
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    assert_eq!(
        noa_code_agent::response_text(&saved.messages.last().unwrap().blocks),
        "Latest final answer"
    );
}

#[test]
fn attached_terminal_focus_updates_to_the_latest_saved_turn() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "ce774c0b-285f-4eea-888b-fdc4732ff674";
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    save_focus_fixture(&transcript, &workspace);
    std::fs::write(state.path("settings.json"), r#"{"viewMode":"focus"}"#).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm");
        command
    };
    let started = command()
        .args([
            "--bg",
            "--resume",
            id,
            "--trust-project-instructions",
            "/color green",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let attached = terminal_sequence_with_stdout(
        command(),
        &["attach", id],
        &[
            ("Latest final answer", "Check the refreshed focus view.\r"),
            ("\x1b[4;1HCheck the refreshed focus view.", "\x1a"),
        ],
        true,
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let screen = text(&attached).1;
    assert!(attached.status.success(), "{screen}");
    let (_, updated) = screen.rsplit_once("\x1b[2J").unwrap();
    assert!(updated.contains("Focus ·"), "{updated}");
    assert!(!updated.contains("Latest final answer"), "{updated}");
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    let latest = saved
        .messages
        .iter()
        .rev()
        .find(|message| message.has_user_input())
        .unwrap();
    assert!(
        noa_code_agent::response_text(&latest.blocks).contains("Check the refreshed focus view.")
    );
}

#[test]
fn working_terminal_focus_toggles_without_queuing_a_turn() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let mut step = 0;
    let result = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "Wait for the focus fixture",
        ],
        true,
        move |screen| {
            let (end, input) = match step {
                0 => (terminal_prompt(screen, "Working · /btw")?, "/focus\r"),
                1 => {
                    let title = terminal_prompt(screen, "Focus ·")?;
                    let prompt = terminal_prompt(&screen[title..], "Wait for the focus fixture")?;
                    std::fs::write(&release, "").unwrap();
                    (title + prompt, "")
                }
                2 => {
                    let hook = terminal_prompt(screen, "The worker completed its hook.")?;
                    let prompt = terminal_prompt(&screen[hook..], "Enter send")?;
                    (hook + prompt, "/exit\r")
                }
                _ => return None,
            };
            step += 1;
            Some((end, input.into()))
        },
    );
    let screen = text(&result).1;
    assert!(result.status.success(), "{screen}");
    assert!(
        screen.find("Focus ·").unwrap() < screen.find("The worker completed its hook.").unwrap()
    );
    assert!(!screen.contains("Queued: /focus"), "{screen}");
}
