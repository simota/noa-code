use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use std::path::Path;
use std::time::Duration;

#[test]
fn interactive_continue_skips_only_sessions_that_started_with_loop() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let ordinary = "550e8400-e29b-41d4-a716-446655440000";
    let recurring = "550e8400-e29b-41d4-a716-446655440001";
    let server = FakeAnthropic::answering(&[
        "Ordinary.",
        "Later loop.",
        "Recurring.",
        "Resumed interactively.",
        "Resumed in print mode.",
    ]);
    let run = |args: &[&str]| {
        let output = noa_code_in_state(Some(&server), args, "", None, Some(&storage.0));
        assert!(output.status.success(), "{}", text(&output).1);
    };
    run(&[
        "--plain",
        "--cwd",
        cwd,
        "--session-id",
        ordinary,
        "Review the ordinary work.",
    ]);
    run(&[
        "--plain",
        "--resume",
        ordinary,
        "/loop Monitor the ordinary work later.",
    ]);
    run(&[
        "--plain",
        "--cwd",
        cwd,
        "--session-id",
        recurring,
        "/loop Check the recurring work.",
    ]);
    let ordinary_transcript =
        storage.path(&format!("noa-code/sessions/{ordinary}/interactive.jsonl"));
    let order_transcripts = || {
        std::fs::File::open(&ordinary_transcript)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1))
            .unwrap();
    };
    order_transcripts();
    run(&[
        "--plain",
        "--cwd",
        cwd,
        "--continue",
        "Resume ordinary work.",
    ]);
    order_transcripts();
    run(&["-p", "--cwd", cwd, "--continue", "Resume recurring work."]);
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    let interactive = user_texts(&requests[3]).join("\n");
    assert!(
        interactive.contains("Review the ordinary work."),
        "{interactive}"
    );
    assert!(
        interactive.contains("Monitor the ordinary work later."),
        "{interactive}"
    );
    assert!(
        !interactive.contains("Check the recurring work."),
        "{interactive}"
    );
    let printed = user_texts(&requests[4]).join("\n");
    assert!(printed.contains("Check the recurring work."), "{printed}");
    assert!(!printed.contains("Review the ordinary work."), "{printed}");
}

#[test]
fn added_working_directories_find_the_saved_session() {
    let storage = Workspace::new();
    let primary = Workspace::new();
    let before_prompt = Workspace::new();
    let after_prompt = Workspace::new();
    let server = FakeAnthropic::answering(&[
        "Saved the project context.",
        "Found latest.",
        "Found by name.",
    ]);
    let command = |cwd: &Path| {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(cwd)
            .env("XDG_STATE_HOME", &storage.0)
            .env("NOA_TEST_TERMINAL_COLUMNS", "140");
        command
    };
    let add_before = format!("/add-dir {}\r", before_prompt.0.display());
    let add_after = format!("/add-dir {}\r", after_prompt.0.display());
    let started = terminal_sequence_with_stdout(
        command(&primary.0),
        &["--model", "sonnet", "--name", "linked-workspace"],
        &[
            ("Enter send", &add_before),
            ("Enter reply", "yes\r"),
            ("Added working directory:", ""),
            ("Enter send", "Keep context from the original project.\r"),
            ("Saved the project context.", ""),
            ("Enter send", &add_after),
            ("Enter reply", "yes\r"),
            ("Added working directory:", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    assert!(started.status.success(), "{:?}", text(&started));
    for (cwd, args) in [
        (&before_prompt.0, &["--continue", "Resume latest."][..]),
        (
            &after_prompt.0,
            &["--resume", "linked-workspace", "Resume by name."][..],
        ),
    ] {
        let output = command(cwd)
            .args(["-p", "--model", "sonnet"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
    }
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    for request in &requests[1..] {
        assert!(
            user_texts(request)
                .join("\n")
                .contains("Keep context from the original project."),
            "{request}"
        );
    }
    let picker = drive_terminal(
        command(&after_prompt.0),
        &["--plain", "--resume"],
        true,
        |screen| {
            let name = terminal_prompt(screen, "linked-workspace")?;
            let choice = terminal_prompt(&screen[name..], "Choose a session number")?;
            Some((name + choice, "\n".into()))
        },
    );
    assert!(picker.status.success(), "{:?}", text(&picker));
    assert!(text(&picker).1.contains("linked-workspace"));
}

#[test]
fn print_can_resume_without_writing_the_existing_or_a_new_session() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let id = "550e8400-e29b-41d4-a716-446655440000";
    let server = FakeAnthropic::answering(&["Original.", "Read-only resume."]);
    let run = |args: &[&str]| {
        let output = noa_code_in_state(Some(&server), args, "", None, Some(&storage.0));
        assert!(output.status.success(), "{}", text(&output).1);
    };
    run(&["-p", "--cwd", cwd, "--session-id", id, "first task"]);
    let path = storage.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let original = std::fs::read(&path).unwrap();
    run(&["-p", "--no-session-persistence", "-r", id, "second task"]);
    assert_eq!(std::fs::read(path).unwrap(), original);
    assert_eq!(
        std::fs::read_dir(storage.path("noa-code/sessions"))
            .unwrap()
            .count(),
        1
    );
    let requests = server.requests();
    let tasks = user_texts(&requests[1]);
    assert!(tasks[0].ends_with("first task"));
    assert!(tasks[1].ends_with("second task"));
}
