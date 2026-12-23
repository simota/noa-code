use super::support::save_pull_request_session;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::os::unix::fs::OpenOptionsExt;

#[test]
fn resume_picker_filters_using_the_branch_saved_with_each_session() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let server =
        FakeAnthropic::answering(&["Saved the baseline notes.", "Saved the feature notes."]);
    workspace.init_git();
    workspace.git(&["switch", "-qc", "baseline"]);
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.test",
        "commit",
        "--allow-empty",
        "-qm",
        "Initial",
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
    let save = |name| {
        let output = command()
            .args(["--plain", "--name", name, "Save these notes."])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
    };
    save("Earlier branch session");
    workspace.git(&["switch", "-qc", "feature"]);
    save("Current branch session");

    let output = terminal_sequence_with_stdout(
        command(),
        &["--resume"],
        &[
            ("Earlier branch session", "\x02"),
            ("Branch: feature", ""),
            ("Current branch session", "\x02"),
            ("Earlier branch session", "\x1b"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let (_, branch) = screen.split_once("Branch: feature").unwrap();
    let (filtered, unfiltered) = branch.split_once("Current worktree").unwrap();
    assert!(filtered.contains("Current branch session"), "{filtered}");
    assert!(!filtered.contains("Earlier branch session"), "{filtered}");
    assert!(
        unfiltered.contains("Earlier branch session"),
        "{unfiltered}"
    );

    let plain = terminal_sequence(
        command(),
        &["--plain", "--resume"],
        &[
            ("Choose a session number", "/branch\n"),
            ("Branch: feature", ""),
            ("Choose a session number", "/branch\n"),
            ("Choose a session number", "\n"),
        ],
    );
    let screen = text(&plain).1;
    assert!(plain.status.success(), "{screen}");
    let (_, branch) = screen.split_once("Branch: feature").unwrap();
    let (filtered, unfiltered) = branch.split_once("Current worktree").unwrap();
    assert!(filtered.contains("Current branch session"), "{filtered}");
    assert!(!filtered.contains("Earlier branch session"), "{filtered}");
    assert!(
        unfiltered.contains("Earlier branch session"),
        "{unfiltered}"
    );
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn resume_picker_searches_by_a_pasted_pull_request_url() {
    use noa_code_core::{Block, Message, Role};

    let storage = Workspace::new();
    let workspace = Workspace::new();
    let selected = save_pull_request_session(
        &storage,
        &workspace,
        "51762ac1-0abd-4534-9e90-eeefaf552b54",
        "Requested changes",
        &[
            Message {
                role: Role::User,
                blocks: vec![Block::Text("Create the change request.".into())],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::ToolCall {
                    id: "create-request".into(),
                    name: "Bash".into(),
                    input: json!({"command":"gh pr create --title Example --body Test"}),
                }],
            },
            Message {
                role: Role::User,
                blocks: vec![Block::ToolResult {
                    call_id: "create-request".into(),
                    content: "https://git.example/team/project/pull/42".into(),
                    parts: vec![],
                    is_error: false,
                }],
            },
        ],
    );
    let other = save_pull_request_session(
        &storage,
        &workspace,
        "51762ac1-0abd-4534-9e90-eeefaf552b55",
        "Same number elsewhere",
        &[Message {
            role: Role::User,
            blocks: vec![Block::Text(
                "Review https://git.example/other/project/pull/42".into(),
            )],
        }],
    );
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &storage.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("NOA_TEST_TERMINAL_COLUMNS", "148")
            .env("TERM", "xterm");
        command
    };
    let mut steps = [
        ("Same number elsewhere", "/Same number elsewhere"),
        (
            "Filter: Same number elsewhere",
            "\x1b[200~https://git.example/team/project/pull/42/files?view=split\x1b[201~",
        ),
        (
            "Filter: https://git.example/team/project/pull/42/files?view=split",
            "",
        ),
        ("Requested changes", "\r"),
        ("Enter send", "/rename Resumed through URL\r"),
        ("Resumed through URL", ""),
        ("Enter send", "\x04\x04"),
    ]
    .into_iter()
    .peekable();
    let output = drive_terminal(command(), &["--resume"], true, move |screen| {
        if let Some(end) = terminal_prompt(screen, "No matching sessions.") {
            return Some((end, "\x03".into()));
        }
        let mut consumed = 0;
        while let Some((label, response)) = steps.peek().copied() {
            consumed += terminal_prompt(&screen[consumed..], label)?;
            steps.next();
            if !response.is_empty() {
                return Some((consumed, response.into()));
            }
        }
        None
    });
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("Filter: https://git.example/team/project/pull/42"),
        "{screen}"
    );
    assert_eq!(
        noa_code_agent::Session::read(&selected)
            .unwrap()
            .name
            .as_deref(),
        Some("Resumed through URL")
    );
    assert_eq!(
        noa_code_agent::Session::read(&other)
            .unwrap()
            .name
            .as_deref(),
        Some("Same number elsewhere")
    );
    let plain = terminal_sequence(
        command(),
        &["--plain", "--resume"],
        &[
            (
                "Choose a session number",
                "https://git.example/team/project/pull/42\n",
            ),
            ("Filter: https://git.example/team/project/pull/42", ""),
            ("Choose a session number", "\n"),
        ],
    );
    let screen = text(&plain).1;
    assert!(plain.status.success(), "{screen}");
    let (_, filtered) = screen
        .split_once("Filter: https://git.example/team/project/pull/42")
        .unwrap();
    assert!(filtered.contains("1  Resumed through URL"), "{filtered}");
    assert!(!filtered.contains("Same number elsewhere"), "{filtered}");
}

#[test]
fn from_pr_matches_the_exact_url_and_resumes_a_session_that_created_it() {
    use noa_code_core::{Block, Message, Role};

    let storage = Workspace::new();
    let workspace = Workspace::new();
    let chosen = save_pull_request_session(
        &storage,
        &workspace,
        "51302ac1-0abd-4534-9e90-eeefaf552b58",
        "Created requested PR",
        &[
            Message {
                role: Role::User,
                blocks: vec![Block::Text("Open the pull request".into())],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::ToolCall {
                    id: "create".into(),
                    name: "Bash".into(),
                    input: json!({"command":"gh pr create --title Example --body Test"}),
                }],
            },
            Message {
                role: Role::User,
                blocks: vec![Block::ToolResult {
                    call_id: "create".into(),
                    content: "https://git.example/team/project/pull/42".into(),
                    parts: vec![],
                    is_error: false,
                }],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("Pull request created.".into())],
            },
        ],
    );
    let other = save_pull_request_session(
        &storage,
        &workspace,
        "51302ac1-0abd-4534-9e90-eeefaf552b59",
        "Different repository PR",
        &[Message {
            role: Role::User,
            blocks: vec![Block::Text(
                "See https://git.example/separate/project/pull/42".into(),
            )],
        }],
    );
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &storage.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint");
    let output = terminal_sequence(
        command,
        &[
            "--plain",
            "--from-pr",
            "https://git.example/team/project/pull/42/files?view=split",
        ],
        &[
            ("Choose a session number (Enter cancels): ", "1\n"),
            ("noa-code> ", "/rename Resumed requested PR\n"),
            ("noa-code> ", "/exit\n"),
        ],
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("1  Created requested PR"), "{screen}");
    assert!(!screen.contains("Different repository PR"), "{screen}");
    let read_name = |path| noa_code_agent::Session::read(path).unwrap().name.unwrap();
    assert_eq!(read_name(&chosen), "Resumed requested PR");
    assert_eq!(read_name(&other), "Different repository PR");
}

#[test]
fn from_pr_number_filters_to_the_current_workspace() {
    use noa_code_core::{Block, Message, Role};

    let storage = Workspace::new();
    let workspace = Workspace::new();
    let other_workspace = Workspace::new();
    for (id, directory, name, link) in [
        (
            "51762ac1-0abd-4534-9e90-eeefaf552b51",
            &workspace,
            "Current workspace MR",
            "https://gitlab.example/team/project/-/merge_requests/42",
        ),
        (
            "51762ac1-0abd-4534-9e90-eeefaf552b52",
            &other_workspace,
            "Other workspace PR",
            "https://bitbucket.org/team/project/pull-requests/42",
        ),
    ] {
        save_pull_request_session(
            &storage,
            directory,
            id,
            name,
            &[Message {
                role: Role::User,
                blocks: vec![Block::Text(format!("Inspect {link}"))],
            }],
        );
    }
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &storage.0);
    let output = terminal_sequence(
        command,
        &["--plain", "--from-pr", "42"],
        &[("Choose a session number (Enter cancels): ", "\n")],
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("1  Current workspace MR"), "{screen}");
    assert!(!screen.contains("Other workspace PR"), "{screen}");
}

#[test]
fn from_pr_attaches_to_a_running_session_with_a_recorded_pull_request() {
    use noa_code_core::{Block, Message, Role};

    let storage = Workspace::new();
    let workspace = Workspace::new();
    let id = "145ccc7d-a088-40cb-a954-7bc50423bf72";
    save_pull_request_session(
        &storage,
        &workspace,
        id,
        "Background pull request",
        &[
            Message {
                role: Role::User,
                blocks: vec![Block::Text("Open a PR for the fix".into())],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("The fix is ready.".into())],
            },
        ],
    );
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &storage.0)
            .env("CLAUDE_CONFIG_DIR", &storage.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm");
        command
    };
    let launched = command()
        .args([
            "--bg",
            "--resume",
            id,
            "--trust-project-instructions",
            "/color blue",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{}", text(&launched).1);
    let url = "https://git.example/team/project/pull/107";
    let links = storage.path(&format!(
        "noa-code/background-sessions/{id}/pull-requests.json"
    ));
    let file = std::fs::OpenOptions::new()
        .mode(0o600)
        .write(true)
        .create_new(true)
        .open(links)
        .unwrap();
    serde_json::to_writer(file, &json!({"urls":[url]})).unwrap();
    let output = terminal_sequence(
        command(),
        &["--plain", "--from-pr", url],
        &[
            ("Choose a session number (Enter cancels): ", "1\n"),
            ("noa-code> ", "/detach\r"),
        ],
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("1  Background pull request"), "{screen}");
    assert!(screen.contains("PgUp/PgDn scroll"), "{screen}");
}
