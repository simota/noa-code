use super::support::save_pull_request_session;
use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::noa_code_on_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::terminal::without_sgr;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::Path;
use std::time::Duration;

#[test]
fn resume_name_finds_other_git_worktrees_and_asks_for_a_choice_on_ambiguity() {
    let storage = Workspace::new();
    let primary = Workspace::new();
    let linked = Workspace::new();
    let unrelated = Workspace::new();
    primary.init_git();
    primary.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.test",
        "commit",
        "--allow-empty",
        "-qm",
        "Initial",
    ]);
    primary.git(&[
        "worktree",
        "add",
        "-qb",
        "linked",
        linked.0.to_str().unwrap(),
    ]);
    let caller = primary.0.to_str().unwrap();
    let name = "Worktree notes";
    let server = FakeAnthropic::answering(&[
        "Saved the other worktree.",
        "Resumed the other worktree.",
        "Saved the main worktree.",
        "Saved an unrelated project.",
    ]);
    let command = |path: &Path| {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(path)
            .env("XDG_STATE_HOME", &storage.0)
            .env("TERM", "xterm")
            .env("NOA_TEST_TERMINAL_COLUMNS", "140");
        command
    };
    let run = |path: &Path, args: &[&str]| {
        let output = command(path).args(args).output().unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
    };
    run(
        &linked.0,
        &["--plain", "--name", name, "Remember the linked worktree."],
    );
    run(
        &primary.0,
        &[
            "--plain",
            "--resume",
            name,
            "Continue from the main checkout.",
        ],
    );
    run(
        &primary.0,
        &["--plain", "--name", name, "Remember the main worktree."],
    );
    run(
        &unrelated.0,
        &[
            "--plain",
            "--name",
            name,
            "This unrelated session must not be shown.",
        ],
    );
    let ambiguous = command(&primary.0)
        .args(["-p", "--resume", name, "Don't choose a session for me."])
        .output()
        .unwrap();
    assert!(!ambiguous.status.success());
    assert!(
        text(&ambiguous)
            .1
            .contains("Several sessions have that name")
    );
    let picked = drive_terminal(
        command(&primary.0),
        &["--plain", "--resume", name],
        false,
        |screen| {
            Some((
                terminal_prompt(screen, "Choose a session number")?,
                "\n".into(),
            ))
        },
    );
    assert!(picked.status.success(), "{:?}", text(&picked));
    let screen = text(&picked).1;
    assert_eq!(screen.matches(name).count(), 2, "{screen}");
    assert!(screen.contains(&format!("Workspace: {caller}")), "{screen}");
    assert!(
        screen.contains(&format!("Workspace: {}", linked.0.display())),
        "{screen}"
    );
    assert!(!screen.contains("This unrelated session must not be shown."));
    save_pull_request_session(
        &storage,
        &primary,
        "51762ac1-0abd-4534-9e90-eeefaf552b53",
        "Another local session",
        &[],
    );
    let rich = terminal_sequence_with_stdout(
        command(&primary.0),
        &["--resume", name],
        &[
            ("Filter: Worktree notes", "\x1b"),
            ("Another local session", "\x1b"),
        ],
        true,
    );
    let rich_screen = text(&rich).1;
    assert!(rich.status.success(), "{rich_screen}");
    let (filtered, unfiltered) = rich_screen
        .split_once("Type to filter or paste a PR URL")
        .unwrap();
    assert!(filtered.contains("Filter: Worktree notes"), "{rich_screen}");
    assert!(!filtered.contains("Another local session"), "{filtered}");
    assert!(unfiltered.contains("Another local session"), "{unfiltered}");
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    let contents = user_texts(&requests[1]).join("\n");
    assert!(
        contents.contains("Remember the linked worktree."),
        "{contents}"
    );
    assert!(
        contents.contains("Continue from the main checkout."),
        "{contents}"
    );
}

#[test]
fn resume_picker_widens_to_worktrees_and_projects_and_copies_a_resume_command() {
    let storage = Workspace::new();
    let primary = Workspace::new();
    let linked = Workspace::new();
    let outside_root = Workspace::new();
    let outside = Workspace(outside_root.path("another project's checkout"));
    std::fs::create_dir(&outside.0).unwrap();
    primary.init_git();
    primary.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.test",
        "commit",
        "--allow-empty",
        "-qm",
        "Initial",
    ]);
    primary.git(&[
        "worktree",
        "add",
        "-qb",
        "linked",
        linked.0.to_str().unwrap(),
    ]);
    let outside_id = "51302ac1-0abd-4534-9e90-eeefaf552b58";
    for (cwd, id, name) in [
        (
            &primary,
            "51302ac1-0abd-4534-9e90-eeefaf552b59",
            "Current project notes",
        ),
        (
            &linked,
            "51302ac1-0abd-4534-9e90-eeefaf552b60",
            "Linked checkout notes",
        ),
        (&outside, outside_id, "Outside project notes"),
    ] {
        save_pull_request_session(&storage, cwd, id, name, &[]);
    }
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&primary.0)
        .env("XDG_STATE_HOME", &storage.0)
        .env("TERM", "xterm")
        .env("SSH_CONNECTION", "clipboard fixture")
        .env_remove("TMUX")
        .env("NOA_TEST_TERMINAL_COLUMNS", "150");
    let mut choices = VecDeque::from([
        ("Current worktree", "Current project notes", "\x17"),
        ("Repository worktrees", "Linked checkout notes", "\x01"),
        ("All projects", "Outside project notes", "\x01"),
        ("Repository worktrees", "Linked checkout notes", "\x17"),
        ("Current worktree", "Current project notes", "\x01"),
        ("All projects", "Outside project notes", "Outside project"),
        ("Filter: Outside project", "Outside project notes", "\r"),
    ]);
    let selected = drive_terminal(command, &["--resume"], true, move |screen| {
        let (heading, label, _) = choices.front()?;
        let start = terminal_prompt(screen, heading)?;
        let end = start + terminal_prompt(&screen[start..], label)?;
        Some((end, choices.pop_front()?.2.into()))
    });
    assert!(selected.status.success(), "{:?}", text(&selected));
    let screen = text(&selected).1;
    let start = screen.find("Current worktree").unwrap();
    let expanded = screen.find("Repository worktrees").unwrap();
    let global = screen.find("All projects").unwrap();
    assert!(!screen[start..expanded].contains("Linked checkout notes"));
    assert!(!screen[expanded..global].contains("Outside project notes"));
    let quoted = outside.0.to_str().unwrap().replace('\'', "'\\''");
    let resume = format!("cd -- '{quoted}' && noa-code --resume '{outside_id}'");
    let osc52 = format!(
        "\x1b]52;c;{}\x07",
        noa_code_core::encode_base64(resume.as_bytes())
    );
    assert!(screen.contains(&osc52), "{screen:?}");
    assert!(screen.contains("Resume command sent to the terminal clipboard."));
}

#[test]
fn resume_picker_previews_and_renames_the_highlighted_session() {
    use noa_code_core::{Block, Message, Role};

    let state = Workspace::new();
    let workspace = Workspace::new();
    let session = |id, name, answer: &str, timestamp| {
        let path = save_pull_request_session(
            &state,
            &workspace,
            id,
            name,
            &[
                Message {
                    role: Role::User,
                    blocks: vec![Block::Text("Check the saved answer.".into())],
                },
                Message {
                    role: Role::Assistant,
                    blocks: vec![Block::Text(answer.into())],
                },
            ],
        );
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(timestamp))
            .unwrap();
        path
    };
    let first = session(
        "51302ac1-0abd-4534-9e90-eeefaf552b58",
        "Most recent fixture",
        "This content belongs to the first fixture.",
        2,
    );
    let second = session(
        "51302ac1-0abd-4534-9e90-eeefaf552b59",
        "Second fixture",
        "This is the saved answer of the second fixture.",
        1,
    );
    let old_first = std::fs::read(&first).unwrap();
    let old_second = std::fs::read(&second).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("ANTHROPIC_BASE_URL", "unused fixture endpoint")
        .env("TERM", "xterm")
        .env("NOA_TEST_TERMINAL_COLUMNS", "140");
    let output = terminal_sequence_with_stdout(
        command,
        &["--resume"],
        &[
            ("Second fixture", "j "),
            ("This is the saved answer of the second fixture.", "\x1b"),
            ("Second fixture", "\x12"),
            ("New session name", "Renamed fixture\r"),
            ("> Renamed fixture", "/Renamed fixture"),
            ("Filter: Renamed fixture", "\x16"),
            ("This is the saved answer of the second fixture.", "\x1b"),
            ("Filter: Renamed fixture", "\x1b"),
            ("Type to filter or paste a PR URL", "\x1b"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Session preview"));
    assert!(!screen.contains("This content belongs to the first fixture."));
    assert_eq!(std::fs::read(first).unwrap(), old_first);
    let bytes = std::fs::read(&second).unwrap();
    let appended: Value =
        serde_json::from_slice(bytes.strip_prefix(old_second.as_slice()).unwrap()).unwrap();
    assert_eq!(appended, json!({"session_name":"Renamed fixture"}));
    let saved = noa_code_agent::Session::read(&second).unwrap();
    assert_eq!(saved.name.as_deref(), Some("Renamed fixture"));
    assert_eq!(saved.messages.len(), 2);
}

#[test]
fn resuming_from_the_picker_names_each_session_and_recalls_the_last_exchange() {
    use noa_code_core::{Block, Message, Role};

    let state = Workspace::new();
    let workspace = Workspace::new();
    for (id, name, answer, timestamp) in [
        (
            "51302ac1-0abd-4534-9e90-eeefaf552b58",
            "Most recent fixture",
            "This content belongs to the first fixture.",
            2,
        ),
        (
            "51302ac1-0abd-4534-9e90-eeefaf552b59",
            "Second fixture",
            "This is the saved answer of the second fixture.",
            1,
        ),
    ] {
        let path = save_pull_request_session(
            &state,
            &workspace,
            id,
            name,
            &[
                Message {
                    role: Role::User,
                    blocks: vec![Block::Text(format!("Check the answer of {name}."))],
                },
                Message {
                    role: Role::Assistant,
                    blocks: vec![Block::Text(answer.into())],
                },
            ],
        );
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(timestamp))
            .unwrap();
    }
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("XDG_CONFIG_HOME", state.path("config"))
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", "unused fixture endpoint")
        .env("TERM", "xterm")
        .env("NOA_TEST_TERMINAL_COLUMNS", "100");
    let output = terminal_sequence_with_stdout(
        command,
        &["--resume"],
        &[
            ("Enter resume", "j"),
            ("Second fixture", "\r"),
            ("Trust this workspace", "\x1b[B\r"),
            ("Ctrl+O shows the full conversation", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = without_sgr(&text(&output).1);
    assert!(screen.contains("Resume a session · Current worktree · 2 sessions"));
    let row = screen
        .lines()
        .find(|line| line.contains("Most recent fixture"))
        .unwrap();
    assert!(row.contains("d ago · 1 task"), "{row:?}");
    assert!(
        screen.contains("You  Check the answer of Second fixture."),
        "{screen}"
    );
    assert!(screen.contains("● This is the saved answer of the second fixture."));
    assert!(!screen.contains("This content belongs to the first fixture."));
}

#[test]
fn resume_picker_recovers_a_removed_project_in_the_current_workspace() {
    let state = Workspace::new();
    let projects = Workspace::new();
    let missing = projects.path("former");
    let current = projects.path("current");
    for (directory, instruction) in [
        (&missing, "Original project instruction."),
        (&current, "Current project instruction."),
    ] {
        std::fs::create_dir(directory).unwrap();
        std::fs::write(directory.join("CLAUDE.md"), instruction).unwrap();
    }
    let id = "51302ac1-0abd-4534-9e90-eeefaf552b58";
    let server = FakeAnthropic::answering(&["Saved notes.", "Recovered conversation."]);
    let command = |cwd: &Path| {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(cwd)
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .env("NOA_TEST_TERMINAL_COLUMNS", "140");
        command
    };
    let saved = command(&missing)
        .args([
            "--plain",
            "--model",
            "sonnet",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--name",
            "Saved project",
            "Remember the original discussion.",
        ])
        .output()
        .unwrap();
    assert!(saved.status.success(), "{:?}", text(&saved));
    let transcript = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let before = std::fs::read(&transcript).unwrap();
    std::fs::rename(&missing, projects.path("removed")).unwrap();
    let resumed = terminal_sequence_with_stdout(
        command(&current),
        &["--plain", "--model", "sonnet", "--resume"],
        &[
            ("Choose a session number", "/all\n"),
            ("Saved project", ""),
            ("Choose a session number", "1\n"),
            ("noa-code> ", "Continue in the current project.\n"),
            ("Recovered conversation.", ""),
            ("noa-code> ", "/exit\n"),
        ],
        true,
    );
    assert!(resumed.status.success(), "{:?}", text(&resumed));
    assert!(
        text(&resumed)
            .1
            .contains("The saved working directory is missing.")
    );
    assert!(std::fs::read(&transcript).unwrap().starts_with(&before));
    let restored = noa_code_agent::Session::read(&transcript).unwrap();
    assert_eq!(restored.config.cwd, current);
    assert_eq!(restored.name.as_deref(), Some("Saved project"));
    assert!(
        restored
            .config
            .system
            .contains("Current project instruction.")
    );
    assert!(
        !restored
            .config
            .system
            .contains("Original project instruction.")
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let tasks = user_texts(&requests[1]).join("\n");
    assert!(
        tasks.contains("Remember the original discussion."),
        "{tasks}"
    );
    assert!(
        tasks.ends_with("Continue in the current project."),
        "{tasks}"
    );
}

#[test]
fn resume_without_an_argument_picks_a_named_session_on_a_terminal() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let server = FakeAnthropic::answering(&[
        "First response.",
        "Print-only response.",
        "Loop response.",
        "Picked response.",
    ]);
    let first = noa_code_in_state(
        Some(&server),
        &[
            "--plain",
            "--cwd",
            cwd,
            "--name",
            "Picker test",
            "first task",
        ],
        "",
        None,
        Some(&storage.0),
    );
    assert!(first.status.success(), "{}", text(&first).1);
    for (mode, name, task) in [
        ("-p", "Print-only test", "Task from a script."),
        ("--plain", "Loop-only test", "/loop Test the loop."),
    ] {
        let output = noa_code_in_state(
            Some(&server),
            &[mode, "--cwd", cwd, "--name", name, task],
            "",
            None,
            Some(&storage.0),
        );
        assert!(output.status.success(), "{:?}", text(&output));
    }
    let output = noa_code_on_terminal(
        &server,
        &["--plain", "--cwd", cwd, "--resume"],
        "1\nfollow-up\n/exit\n",
        None,
        Some(&storage.0),
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("1  Picker test"), "{stderr}");
    assert!(!stderr.contains("Print-only test"), "{stderr}");
    assert!(!stderr.contains("Loop-only test"), "{stderr}");
    assert!(stdout.contains("Picked response."), "{stdout}");
    let requests = server.requests();
    let tasks = user_texts(&requests[3]);
    assert_eq!(tasks.len(), 2);
    assert!(tasks[0].ends_with("first task"), "{tasks:?}");
    assert!(tasks[1].ends_with("follow-up"), "{tasks:?}");
}

#[test]
fn headless_resume_uses_launch_permissions_without_plan_approval() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["Finished.", "Finished."]);
    for mode in ["plan", "acceptEdits"] {
        let path = workspace.path(&format!("{mode}.jsonl"));
        drop(
            noa_code_agent::Session::create(
                &path,
                noa_code_agent::SessionConfig {
                    cwd: workspace.0.clone(),
                    provider: "anthropic".into(),
                    model: "claude-opus-4-6".into(),
                    effort: "low".into(),
                    permissions: mode.into(),
                    compaction: true,
                    system: "Use the fixture.".into(),
                    agent: None,
                },
            )
            .unwrap(),
        );
        let output = noa_code_command(Some(&server), None)
            .current_dir(&workspace.0)
            .args([
                "-p",
                "--resume",
                path.to_str().unwrap(),
                "--settings",
                r#"{"permissions":{"defaultMode":"default"}}"#,
                "--output-format",
                "stream-json",
                "--verbose",
                "Continue this conversation.",
            ])
            .output()
            .unwrap();
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stderr}\n{stdout}");
        let initialized = stdout
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|event| event["subtype"] == "init")
            .unwrap();
        assert_eq!(
            initialized["permissionMode"], "default",
            "saved mode {mode}"
        );
    }
}
