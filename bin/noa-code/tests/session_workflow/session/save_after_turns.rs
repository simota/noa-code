use super::support::append_torn_tail;
use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_with_result;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::bash_batch;
use crate::support::replies::reply;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::without_session_time;
use crate::support::workspace::Workspace;
use serde_json::Value;

fn stable_session_records(session: &str) -> Vec<Value> {
    session
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|record| record.get("session_duration_ms").is_none())
        .map(|mut record| {
            if let Some(input) = record["task_input"].as_object_mut() {
                input.remove("checkpoint");
            }
            if let Some(metrics) = record["request_metrics"].as_object_mut() {
                metrics.remove("duration_ms");
                if let Some(activity) = metrics["activity"].as_object_mut() {
                    activity.remove("id");
                    activity.remove("unix_seconds");
                }
            }
            record
        })
        .collect()
}

#[test]
fn saving_and_exporting_after_a_completed_turn_keep_its_report() {
    let workspace = Workspace::new();
    let dir = workspace.path("");
    let dir = dir.to_str().unwrap();
    let server = FakeAnthropic::answering(&["The answer."]);
    let output = noa_code(
        Some(&server),
        &[
            "repl",
            "--plain",
            "--cwd",
            dir,
            "--permissions",
            "read-only",
        ],
        "question\n/save done.jsonl\n/export done.md\n",
    );
    assert!(output.status.success(), "{}", text(&output).1);

    let transcript = std::fs::read_to_string(workspace.path("done.md")).unwrap();
    assert!(transcript.contains("- Status: completed"), "{transcript}");
    assert!(
        transcript.contains("## Final report\n\nThe answer.\n"),
        "{transcript}"
    );

    let listed = text(&noa_code(None, &["sessions", dir], "")).0;
    assert!(listed.contains("done.jsonl  ·  completed  ·"), "{listed}");

    let session = workspace.path("done.jsonl");
    let complete = std::fs::read(&session).unwrap();
    append_torn_tail(&session);
    let original = std::fs::read(&session).unwrap();
    let fork = workspace.path("copy.jsonl");
    let copied = noa_code(
        None,
        &[
            "exec",
            "--resume",
            session.to_str().unwrap(),
            "--session",
            fork.to_str().unwrap(),
        ],
        "",
    );
    assert!(copied.status.success(), "{}", text(&copied).1);
    assert_eq!(text(&copied).0, "The answer.\n");
    assert!(
        std::fs::read(&session).unwrap() == original,
        "report fork altered the source"
    );
    assert!(
        without_session_time(&std::fs::read(&fork).unwrap()) == without_session_time(&complete),
        "report fork lost complete records"
    );

    let resumed = noa_code(None, &["exec", "--resume", session.to_str().unwrap()], "");
    let (stdout, stderr) = text(&resumed);
    assert!(resumed.status.success(), "{stderr}");
    assert_eq!(stdout, "The answer.\n");
    assert!(
        std::fs::read(&session).unwrap() == complete,
        "resume did not repair the tail"
    );
}

#[test]
fn saving_an_active_log_preserves_prior_turns_and_appends_only_to_the_copy() {
    let workspace = Workspace::new();
    let source = workspace.path("active.jsonl");
    let server = FakeAnthropic::answering(&["Answer one.", "Answer two.", "Answer three."]);
    let output = noa_code(
        Some(&server),
        &[
            "repl",
            "--plain",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--permissions",
            "read-only",
            "--session",
            source.to_str().unwrap(),
        ],
        "first\nsecond\n/save copy.jsonl\nthird\n",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let source = std::fs::read_to_string(source).unwrap();
    let copy = std::fs::read_to_string(workspace.path("copy.jsonl")).unwrap();
    assert!(source.contains("\"completed_report\":\"Answer one.\""));
    assert!(source.ends_with("{\"completed_report\":\"Answer two.\"}\n"));
    let appended = copy
        .strip_prefix(&source)
        .expect("/save lost complete records");
    assert!(appended.contains("third"));
    assert!(appended.contains("\"completed_report\":\"Answer three.\""));
}

#[test]
fn the_first_save_after_two_turns_matches_a_session_logged_from_startup() {
    let workspace = Workspace::new();
    let args = [
        "repl",
        "--plain",
        "--cwd",
        workspace.0.to_str().unwrap(),
        "--permissions",
        "full",
    ];
    let answers = vec![
        bash_batch(&[
            ("success", "printf 'successful tool output\\n'"),
            ("failure", "printf 'failed tool output\\n'; exit 3"),
        ]),
        reply("Answer one.", "end_turn"),
        reply("Answer two.", "end_turn"),
    ];
    let server = FakeAnthropic::serving(answers.clone());
    let late = noa_code(Some(&server), &args, "first\nsecond\n/save late.jsonl\n");
    assert!(late.status.success(), "{}", text(&late).1);
    let late_requests = server.requests();

    let live_path = workspace.path("live.jsonl");
    let mut live_args = args.to_vec();
    live_args.extend(["--session", live_path.to_str().unwrap()]);
    let server = FakeAnthropic::serving(answers);
    let live = noa_code(Some(&server), &live_args, "first\nsecond\n");
    assert!(live.status.success(), "{}", text(&live).1);
    assert_eq!(server.requests(), late_requests);
    let reference = std::fs::read_to_string(live_path).unwrap();
    assert_eq!(reference.matches("successful tool output\\n").count(), 1);
    assert_eq!(reference.matches("failed tool output\\n").count(), 1);
    assert!(reference.contains("{\"completed_report\":\"Answer one.\"}\n"));
    assert!(reference.ends_with("{\"completed_report\":\"Answer two.\"}\n"));
    assert_eq!(
        stable_session_records(&std::fs::read_to_string(workspace.path("late.jsonl")).unwrap()),
        stable_session_records(&reference)
    );
}

#[test]
fn export_immediately_after_handoff_shows_the_new_empty_conversation() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["Previous answer."]);
    let output = noa_code(
        Some(&server),
        &[
            "repl",
            "--plain",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--permissions",
            "read-only",
        ],
        "previous task\n/handoff\n/export fresh.md\n",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let transcript = std::fs::read_to_string(workspace.path("fresh.md")).unwrap();
    assert!(transcript.contains("- Status: empty\n"), "{transcript}");
    for stale in [
        "## Task",
        "previous task",
        "## Final report",
        "Previous answer.",
    ] {
        assert!(!transcript.contains(stale), "{transcript}");
    }
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn handoff_keeps_saving_an_automatically_saved_session_as_a_new_one() {
    let state = Workspace::new();
    let config = Workspace::new();
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["First answer.", "Second answer."]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &config.0)
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let output = terminal_sequence(
        command,
        &[
            "--plain",
            "--trust-project-instructions",
            "--model",
            "haiku",
        ],
        &[
            ("noa-code> ", "first question\n"),
            ("noa-code> ", "/handoff\n"),
            ("noa-code> ", "second question\n"),
            ("noa-code> ", "/exit\n"),
        ],
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}{stderr}");
    assert!(
        format!("{stdout}{stderr}")
            .contains("Later turns are saved automatically as a new session."),
        "{stdout}{stderr}"
    );
    let sessions = std::fs::read_dir(state.path("noa-code/sessions"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join("interactive.jsonl"))
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .collect::<Vec<_>>();
    assert_eq!(sessions.len(), 2, "{stdout}{stderr}");
    let answered = |answer: &str| sessions.iter().filter(|log| log.contains(answer)).count();
    assert_eq!(answered("Second answer."), 1);
}

#[test]
fn a_missing_turn_start_tree_fails_resume_without_sending_a_review() {
    let workspace = Workspace::new();
    workspace.init_git();
    std::fs::write(workspace.path("tracked"), "original tree").unwrap();
    workspace.git(&["add", "tracked"]);
    workspace.git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "base",
    ]);
    let logs = Workspace::new();
    let session = logs.path("work.jsonl");
    let session = session.to_str().unwrap();
    let server = FakeAnthropic::answering(&["Finished.", r#"{"findings":[]}"#]);
    let first = noa_code(
        Some(&server),
        &[
            "exec",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--session",
            session,
            "--review",
            "--review-provider",
            "anthropic",
            "review my task",
        ],
        "",
    );
    assert!(first.status.success(), "{}", text(&first).1);
    assert_eq!(server.requests().len(), 2);

    std::fs::rename(workspace.path(".git"), logs.path("original.git")).unwrap();
    workspace.init_git();
    let reviewer = FakeAnthropic::answering(&[r#"{"findings":[]}"#]);
    let report = logs.path("result");
    let resumed = noa_code_with_result(
        Some(&reviewer),
        &[
            "exec",
            "--resume",
            session,
            "--review",
            "--review-provider",
            "anthropic",
        ],
        "",
        Some(&report),
    );
    assert!(!resumed.status.success());
    let reason = std::fs::read_to_string(&report).unwrap();
    assert!(
        reason.contains("turn-start Git tree") && reason.contains("unavailable"),
        "{reason}"
    );
    assert!(reviewer.requests().is_empty());
}
