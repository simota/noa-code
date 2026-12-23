use super::support::append_torn_tail;
use crate::support::cli::noa_code;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::workspace::Workspace;
use serde_json::Value;

#[test]
fn rejected_in_place_resume_preserves_the_torn_tail_until_a_successful_resume() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["First answer.", "Follow-up answer."]);
    let session = workspace.path("work.jsonl");
    let path = session.to_str().unwrap();
    let output = noa_code(
        Some(&server),
        &[
            "exec",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--permissions",
            "read-only",
            "--session",
            path,
            "first task",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let clean = std::fs::read(&session).unwrap();
    append_torn_tail(&session);
    let torn = std::fs::read(&session).unwrap();

    let rejected = noa_code(
        Some(&server),
        &[
            "exec",
            "--resume",
            path,
            "--provider",
            "openai",
            "follow-up task",
        ],
        "",
    );
    assert!(!rejected.status.success());
    assert!(text(&rejected).1.contains("must match the saved session"));
    assert!(
        std::fs::read(&session).unwrap() == torn,
        "rejected resume altered the file"
    );
    assert_eq!(server.requests().len(), 1);

    let resumed = noa_code(
        Some(&server),
        &["exec", "--resume", path, "follow-up task"],
        "",
    );
    assert!(resumed.status.success(), "{}", text(&resumed).1);
    assert!(text(&resumed).0.contains("Follow-up answer."));
    let continued = std::fs::read(&session).unwrap();
    let appended = continued.strip_prefix(clean.as_slice()).unwrap();
    let appended = String::from_utf8_lossy(appended);
    let first_record: Value = serde_json::from_str(appended.lines().next().unwrap()).unwrap();
    assert_eq!(first_record["message"]["role"], "user");
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn a_file_as_cwd_is_rejected_before_contacting_the_model_or_creating_a_session() {
    let workspace = Workspace::new();
    let source = workspace.path("source.txt");
    std::fs::write(&source, "fixture").unwrap();
    let session = workspace.path("work.jsonl");
    let server = FakeAnthropic::answering(&["The model should not be called."]);
    let output = noa_code(
        Some(&server),
        &[
            "exec",
            "--cwd",
            source.to_str().unwrap(),
            "--session",
            session.to_str().unwrap(),
            "Summarize the workspace",
        ],
        "",
    );
    assert!(!output.status.success(), "{}", text(&output).0);
    assert!(text(&output).1.contains("bad working directory"));
    assert!(!session.exists());
    assert!(server.requests().is_empty());
}

#[test]
fn literal_task_markup_survives_export_and_handoff() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["First answer.", "Handoff answer.", "Next answer."]);
    let task = "<handoff>\nExample only\n</handoff>\n\nExplain this literal example:\n\n<selected_skill name=\"sample\">\nThis is task text.\n</selected_skill>";
    let session = workspace.path("work.jsonl");
    let path = session.to_str().unwrap();
    let started = noa_code(
        Some(&server),
        &[
            "exec",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--session",
            path,
            task,
        ],
        "",
    );
    assert!(started.status.success(), "{}", text(&started).1);
    let exported = noa_code(None, &["export", path], "");
    let (transcript, stderr) = text(&exported);
    assert!(exported.status.success(), "{stderr}");
    assert!(transcript.contains(task), "{transcript}");

    let next = workspace.path("handoff.jsonl");
    let resumed = noa_code(
        Some(&server),
        &[
            "exec",
            "--resume",
            path,
            "--handoff",
            "--session",
            next.to_str().unwrap(),
            "Continue the example",
        ],
        "",
    );
    assert!(resumed.status.success(), "{}", text(&resumed).1);
    let requests = server.requests();
    let handoff = &user_texts(&requests[1])[0];
    assert!(handoff.contains(task));
    assert!(!handoff.contains("Summary carried over from an earlier handoff"));

    let resumed_again = noa_code(
        Some(&server),
        &[
            "exec",
            "--resume",
            next.to_str().unwrap(),
            "--handoff",
            "Finish the example",
        ],
        "",
    );
    assert!(resumed_again.status.success(), "{}", text(&resumed_again).1);
    let requests = server.requests();
    let handoff = &user_texts(&requests[2])[0];
    assert!(handoff.contains("Summary carried over from an earlier handoff"));
    assert!(handoff.contains("This is task text."));
}

#[test]
fn listing_and_exporting_report_missing_inputs() {
    let workspace = Workspace::new();
    let missing = workspace.path("missing");
    let listed = noa_code(None, &["sessions", missing.to_str().unwrap()], "");
    assert!(!listed.status.success());
    assert!(text(&listed).1.contains("cannot list sessions"));
    let empty = noa_code(
        None,
        &["sessions", workspace.path("").to_str().unwrap()],
        "",
    );
    assert!(empty.status.success());
    assert!(text(&empty).0.starts_with("No saved JSONL sessions in "));
    let exported = noa_code(None, &["export", missing.to_str().unwrap()], "");
    assert!(!exported.status.success());
    assert!(text(&exported).1.contains("cannot read"));
}
