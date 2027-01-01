use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::private;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use std::process::Output;
use std::time::{Duration, Instant, SystemTime};

fn order_transcripts_oldest_first(paths: impl IntoIterator<Item = std::path::PathBuf>) {
    let base = SystemTime::now();
    for (offset, path) in (0..).zip(paths) {
        let file = std::fs::File::open(path).unwrap();
        let created = file.metadata().unwrap().created().unwrap();
        file.set_modified(base + Duration::from_secs(offset))
            .unwrap();
        assert_eq!(file.metadata().unwrap().created().unwrap(), created);
    }
}

#[test]
fn continue_searches_the_current_workspace_and_fork_keeps_the_original_history() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let elsewhere = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let origin = "550e8400-e29b-41d4-a716-446655440000";
    let fork = "01df9b7f-4914-447a-94be-6e49dfbcf664";
    let server = FakeAnthropic::answering(&["First.", "Elsewhere.", "Forked.", "Original."]);
    let run = |args: &[&str]| {
        let output = noa_code_in_state(Some(&server), args, "", None, Some(&storage.0));
        assert!(output.status.success(), "{}", text(&output).1);
    };
    run(&["-p", "--cwd", cwd, "--session-id", origin, "first task"]);
    let origin_path = storage.path(&format!("noa-code/sessions/{origin}/print.jsonl"));
    let original = std::fs::read(&origin_path).unwrap();
    run(&["-p", "--cwd", elsewhere.0.to_str().unwrap(), "other task"]);
    run(&[
        "-p",
        "-c",
        "--cwd",
        cwd,
        "--fork-session",
        "--session-id",
        fork,
        "fork task",
    ]);
    assert_eq!(std::fs::read(&origin_path).unwrap(), original);
    let fork_path = storage.path(&format!("noa-code/sessions/{fork}/print.jsonl"));
    assert!(std::fs::read(fork_path).unwrap().starts_with(&original));
    run(&["-p", "-r", origin, "original follow-up"]);
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    for (request, follow_up) in [
        (&requests[2], "fork task"),
        (&requests[3], "original follow-up"),
    ] {
        let sent = user_texts(request);
        assert_eq!(sent.len(), 2);
        assert!(sent[0].ends_with("first task"), "{sent:?}");
        assert!(sent[1].ends_with(follow_up), "{sent:?}");
    }
}

#[test]
fn interactive_continue_skips_a_newer_print_session() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let interactive = "550e8400-e29b-41d4-a716-446655440000";
    let server = FakeAnthropic::answering(&["Interactive.", "Print.", "Continued."]);
    let run = |args: &[&str]| {
        let output = noa_code_in_state(Some(&server), args, "", None, Some(&storage.0));
        assert!(output.status.success(), "{}", text(&output).1);
    };
    run(&[
        "--plain",
        "--cwd",
        cwd,
        "--session-id",
        interactive,
        "interactive task",
    ]);
    let transcript = storage.path(&format!(
        "noa-code/sessions/{interactive}/interactive.jsonl"
    ));
    assert!(private(&transcript));
    std::fs::File::open(transcript)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
        .unwrap();
    run(&["-p", "--cwd", cwd, "print task"]);
    run(&[
        "--plain",
        "--continue",
        "--cwd",
        cwd,
        "interactive follow-up",
    ]);
    let requests = server.requests();
    let tasks = user_texts(&requests[2]);
    assert_eq!(tasks.len(), 2);
    assert!(tasks[0].ends_with("interactive task"), "{tasks:?}");
    assert!(tasks[1].ends_with("interactive follow-up"), "{tasks:?}");
}

#[test]
fn interactive_continue_can_open_a_finished_background_conversation() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let normal = "550e8400-e29b-41d4-a716-446655440000";
    let worker = "550e8400-e29b-41d4-a716-446655440001";
    let print = "550e8400-e29b-41d4-a716-446655440002";
    let server = FakeAnthropic::answering(&[
        "Saved ordinary work.",
        "Saved background work.",
        "Saved print-only work.",
        "Continued while the worker was live.",
        "Continued after the worker stopped.",
    ]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &storage.0);
        command
    };
    let check = |output: Output| assert!(output.status.success(), "{:?}", text(&output));
    check(
        command()
            .args([
                "--plain",
                "--session-id",
                normal,
                "Remember ordinary notes.",
            ])
            .output()
            .unwrap(),
    );
    check(
        command()
            .args([
                "--bg",
                "--trust-project-instructions",
                "--session-id",
                worker,
                "Remember background notes.",
            ])
            .output()
            .unwrap(),
    );
    let transcript = |id, name| storage.path(&format!("noa-code/sessions/{id}/{name}.jsonl"));
    let background = transcript(worker, "print");
    let deadline = Instant::now() + Duration::from_secs(8);
    while !std::fs::read_to_string(&background)
        .is_ok_and(|history| history.contains("Saved background work."))
    {
        assert!(
            Instant::now() < deadline,
            "background turn did not save its response"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    check(
        command()
            .args(["-p", "--session-id", print, "Remember print-only notes."])
            .output()
            .unwrap(),
    );
    let order_transcripts = || {
        order_transcripts_oldest_first([
            transcript(normal, "interactive"),
            background.clone(),
            transcript(print, "print"),
        ]);
    };
    order_transcripts();
    let live = command()
        .args(["--plain", "--continue", "Resume while the worker is live."])
        .output()
        .unwrap();
    check(command().args(["stop", worker]).output().unwrap());
    check(live);
    order_transcripts();
    check(
        command()
            .args(["--plain", "--continue", "Resume after the worker stopped."])
            .output()
            .unwrap(),
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    let live = user_texts(&requests[3]).join("\n");
    assert!(live.contains("Remember ordinary notes."), "{live}");
    assert!(!live.contains("Remember background notes."), "{live}");
    let finished = user_texts(&requests[4]).join("\n");
    assert!(
        finished.contains("Remember background notes."),
        "{finished}"
    );
    assert!(
        !finished.contains("Remember print-only notes."),
        "{finished}"
    );
    assert!(
        std::fs::read_to_string(background)
            .unwrap()
            .contains("Resume after the worker stopped.")
    );
}

#[test]
fn continue_reports_the_most_recent_conversation_moved_to_the_background() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let older = "550e8400-e29b-41d4-a716-446655440010";
    let moved = "550e8400-e29b-41d4-a716-446655440011";
    let newer = "550e8400-e29b-41d4-a716-446655440012";
    let server = FakeAnthropic::answering(&[
        "The older session is saved.",
        "This session is ready to move.",
        "The newer session is saved.",
        "Continued the newer session.",
        "Continued past the newer and moved sessions.",
        "Continued the stopped session.",
    ]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &storage.0)
            .env("TERM", "xterm");
        command
    };
    let run = |args: &[&str]| command().args(args).output().unwrap();
    let check = |output: Output| assert!(output.status.success(), "{:?}", text(&output));
    check(run(&[
        "--plain",
        "--session-id",
        older,
        "Save the older conversation.",
    ]));
    let handoff = terminal_sequence_with_stdout(
        command(),
        &[
            "--trust-project-instructions",
            "--session-id",
            moved,
            "Save the conversation to move.",
        ],
        &[
            ("This session is ready to move.", ""),
            ("Enter send", "/bg\r"),
        ],
        true,
    );
    let screen = text(&handoff).1;
    assert!(
        handoff.status.success() && screen.contains("Background session 550e8400"),
        "{screen}"
    );
    let order = |ids: &[&str]| {
        order_transcripts_oldest_first(
            ids.iter()
                .map(|id| storage.path(&format!("noa-code/sessions/{id}/interactive.jsonl"))),
        );
    };
    order(&[older, moved]);
    for flags in [["--plain", "--continue"], ["-p", "--continue"]] {
        let rejected = run(&[flags[0], flags[1], "This should never run."]);
        let (stdout, stderr) = text(&rejected);
        assert_eq!(
            rejected.status.code(),
            Some(1),
            "{flags:?} after /bg: {stdout}\n{stderr}"
        );
        assert!(stdout.is_empty(), "{stdout}");
        assert!(
            stderr.contains("Your most recent conversation is running in the background"),
            "{stderr}"
        );
        assert!(
            stderr.contains(&format!("noa-code attach {moved}")),
            "{stderr}"
        );
    }
    assert_eq!(server.requests().len(), 2);
    check(run(&[
        "--plain",
        "--session-id",
        newer,
        "Save the newer conversation.",
    ]));
    order(&[older, moved, newer]);
    check(run(&[
        "--plain",
        "--continue",
        "Follow up on the newest conversation.",
    ]));
    order(&[older, moved, newer]);
    let open = noa_code_agent::SessionResume::open(
        &storage.path(&format!("noa-code/sessions/{newer}/interactive.jsonl")),
    )
    .unwrap();
    let linked_state = storage.path("linked-state");
    std::os::unix::fs::symlink(&storage.0, &linked_state).unwrap();
    let skipped = command()
        .env("XDG_STATE_HOME", &linked_state)
        .args([
            "--plain",
            "--continue",
            "Follow up on the free conversation.",
        ])
        .output()
        .unwrap();
    drop(open);
    assert!(
        text(&skipped)
            .1
            .contains("Your 2 most recent conversations are open"),
        "{:?}",
        text(&skipped)
    );
    check(skipped);
    check(run(&["stop", moved]));
    order(&[newer, older, moved]);
    check(run(&[
        "--plain",
        "--continue",
        "Follow up on the stopped conversation.",
    ]));
    let requests = server.requests();
    assert_eq!(requests.len(), 6);
    assert!(
        user_texts(&requests[4])
            .join("\n")
            .contains("Save the older conversation.")
    );
    assert!(
        user_texts(&requests[3])
            .join("\n")
            .contains("Save the newer conversation.")
    );
    assert!(
        user_texts(&requests[5])
            .join("\n")
            .contains("Save the conversation to move.")
    );
}

const OLDEST: &str = "550e8400-e29b-41d4-a716-446655440020";
const MIDDLE: &str = "550e8400-e29b-41d4-a716-446655440021";
const NEWEST: &str = "550e8400-e29b-41d4-a716-446655440022";

struct SavedConversations {
    storage: Workspace,
    workspace: Workspace,
    server: FakeAnthropic,
}

impl SavedConversations {
    fn new() -> Self {
        let saved = Self {
            storage: Workspace::new(),
            workspace: Workspace::new(),
            server: FakeAnthropic::answering(&[
                "Oldest saved.",
                "Middle saved.",
                "Newest saved.",
                "Continued once.",
                "Continued twice.",
            ]),
        };
        for (id, task) in [
            (OLDEST, "oldest task"),
            (MIDDLE, "middle task"),
            (NEWEST, "newest task"),
        ] {
            let output = saved.run(&["--plain", "--session-id", id, task]);
            assert!(output.status.success(), "{:?}", text(&output));
        }
        order_transcripts_oldest_first([OLDEST, MIDDLE, NEWEST].map(|id| saved.transcript(id)));
        saved
    }

    fn command(&self) -> std::process::Command {
        let mut command = noa_code_command(Some(&self.server), None);
        command
            .current_dir(&self.workspace.0)
            .env("XDG_STATE_HOME", &self.storage.0);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }

    fn transcript(&self, id: &str) -> std::path::PathBuf {
        self.storage
            .path(&format!("noa-code/sessions/{id}/interactive.jsonl"))
    }

    fn open(&self, id: &str) -> noa_code_agent::SessionResume {
        noa_code_agent::SessionResume::open(&self.transcript(id)).unwrap()
    }
}

#[test]
fn continue_skips_conversations_open_elsewhere_and_says_so() {
    let saved = SavedConversations::new();
    let newest = saved.open(NEWEST);
    let untouched = std::fs::read(saved.transcript(NEWEST)).unwrap();

    let skipped_one = saved.run(&["--plain", "--continue", "follow-up one"]);
    let (_, stderr) = text(&skipped_one);
    assert!(skipped_one.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "Your most recent conversation is open in another noa-code process.\nContinuing the next most recent one."
        ),
        "{stderr}"
    );

    order_transcripts_oldest_first([OLDEST, MIDDLE, NEWEST].map(|id| saved.transcript(id)));
    let middle = saved.open(MIDDLE);
    let skipped_two = saved.run(&["-p", "-c", "follow-up two"]);
    let (stdout, stderr) = text(&skipped_two);
    assert!(skipped_two.status.success(), "{stderr}");
    assert_eq!(stdout.trim(), "Continued twice.");
    assert!(
        stderr.contains("Your 2 most recent conversations are open in other noa-code processes."),
        "{stderr}"
    );

    let requests = saved.server.requests();
    for (request, first, follow_up) in [
        (&requests[3], "middle task", "follow-up one"),
        (&requests[4], "oldest task", "follow-up two"),
    ] {
        let sent = user_texts(request);
        assert!(sent[0].ends_with(first), "{sent:?}");
        assert!(sent.last().unwrap().ends_with(follow_up), "{sent:?}");
    }
    assert_eq!(std::fs::read(saved.transcript(NEWEST)).unwrap(), untouched);
    drop((newest, middle));
}

#[test]
fn continue_fails_without_a_new_conversation_when_every_one_is_open_elsewhere() {
    let saved = SavedConversations::new();
    let open = [OLDEST, MIDDLE, NEWEST].map(|id| saved.open(id));
    let rejected = saved.run(&["-p", "-c", "This should never run."]);
    let (stdout, stderr) = text(&rejected);
    assert_eq!(rejected.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(
        stderr.contains(NEWEST) && stderr.contains("it is open in another noa-code process"),
        "{stderr}"
    );
    assert!(!stderr.contains("Continuing"), "{stderr}");
    assert_eq!(saved.server.requests().len(), 3);

    drop(open);
    let continued = saved.run(&["-p", "-c", "Continue after closing."]);
    let (_, stderr) = text(&continued);
    assert!(continued.status.success(), "{stderr}");
    assert!(!stderr.contains("open in another"), "{stderr}");
    let requests = saved.server.requests();
    assert!(user_texts(&requests[3])[0].ends_with("newest task"));
}

#[test]
fn continue_with_a_fork_copies_the_most_recent_conversation_even_while_it_is_open() {
    let saved = SavedConversations::new();
    let _newest = saved.open(NEWEST);
    let forked = saved.run(&["-p", "-c", "--fork-session", "fork task"]);
    let (_, stderr) = text(&forked);
    assert!(forked.status.success(), "{stderr}");
    assert!(!stderr.contains("open in another"), "{stderr}");
    let requests = saved.server.requests();
    assert!(user_texts(&requests[3])[0].ends_with("newest task"));
}

#[test]
fn the_terminal_shows_which_conversations_continue_skipped() {
    for fullscreen in ["0", "1"] {
        let saved = SavedConversations::new();
        let _newest = saved.open(NEWEST);
        let mut command = saved.command();
        command
            .env("TERM", "xterm-256color")
            .env("CLAUDE_CODE_NO_FLICKER", fullscreen);
        let output = terminal_sequence_with_stdout(
            command,
            &["--trust-project-instructions", "--continue"],
            &[
                ("most recent conversation is open in another", ""),
                ("Enter send", "typed follow-up\r"),
                ("Continued once.", ""),
                ("Enter send", "/exit\r"),
            ],
            true,
        );
        let screen = text(&output).1;
        assert!(output.status.success(), "{fullscreen}: {screen}");
        let sent = user_texts(&saved.server.requests()[3]);
        assert!(sent[0].ends_with("middle task"), "{fullscreen}: {sent:?}");
    }
}
