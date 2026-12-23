use super::support::noa_code_with_approval;
use crate::support::cli::noa_code;
use crate::support::cli::noa_code_with_result;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::bash_batch;
use crate::support::replies::reply;
use crate::support::terminal::without_session_time;
use crate::support::workspace::Workspace;
use serde_json::Value;

fn verification_config(
    config: &Workspace,
    workspace: &Workspace,
    command: &str,
) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = config.path("noa-code/verification.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let contents = serde_json::json!({(workspace.0.to_str().unwrap()): command});
    std::fs::write(&path, contents.to_string()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    path
}

fn run_with_verification(
    config: &Workspace,
    workspace: &Workspace,
    server: &FakeAnthropic,
    mode: &str,
) -> std::process::Output {
    crate::support::cli::noa_code_command(Some(server), Some(&config.path("report")))
        .env("XDG_CONFIG_HOME", &config.0)
        .env("XDG_STATE_HOME", &config.0)
        .current_dir(&workspace.0)
        .args(["exec", "--permissions", mode, "implement change"])
        .output()
        .unwrap()
}

#[test]
fn personal_verification_checks_again_after_a_change_and_rejects_failure() {
    let config = Workspace::new();
    let workspace = Workspace::new();
    workspace.init_git();
    verification_config(
        &config,
        &workspace,
        "echo checked >> runs; if test -f changed; then echo regression; exit 1; fi",
    );
    let server = FakeAnthropic::serving(vec![
        reply("Completed.", "end_turn"),
        bash_batch(&[("edit-after-check", "touch changed")]),
        reply("Updated.", "end_turn"),
        reply("Finished.", "end_turn"),
    ]);
    let output = run_with_verification(&config, &workspace, &server, "full");
    assert!(!output.status.success(), "{:?}", text(&output));
    assert_eq!(
        std::fs::read_to_string(workspace.path("runs")).unwrap(),
        "checked\nchecked\n"
    );
    let report = std::fs::read_to_string(config.path("report")).unwrap();
    assert!(
        report.contains("required verification did not pass") && report.contains("regression"),
        "{report}"
    );
    assert_eq!(server.requests().len(), 4);
}

#[test]
fn personal_verification_only_runs_in_the_selected_writable_directory() {
    let config = Workspace::new();
    let workspace = Workspace::new();
    let other = Workspace::new();
    verification_config(&config, &workspace, "echo verified > marker");
    verification_config(&other, &other, "touch untrusted");
    let server = FakeAnthropic::answering(&["Read.", "Other.", "Done.", "Verified."]);
    for (directory, mode) in [
        (&workspace, "read-only"),
        (&other, "full"),
        (&workspace, "full"),
    ] {
        let output = run_with_verification(&config, directory, &server, mode);
        assert!(output.status.success(), "{:?}", text(&output));
        assert_eq!(
            directory.path("marker").exists(),
            mode == "full" && directory.0 == workspace.0
        );
    }
    assert!(!other.path("untrusted").exists());
    assert_eq!(server.requests().len(), 4);
}

#[test]
fn personal_verification_refuses_a_config_inside_the_repository() {
    let workspace = Workspace::new();
    workspace.init_git();
    verification_config(&workspace, &workspace, "touch untrusted");
    let server = FakeAnthropic::answering(&["Unexpected request."]);
    let output = run_with_verification(&workspace, &workspace, &server, "full");
    assert!(!output.status.success());
    assert!(
        text(&output).1.contains("outside the workspace"),
        "{:?}",
        text(&output)
    );
    assert!(server.requests().is_empty());
    assert!(!workspace.path("untrusted").exists());
}

#[test]
fn personal_verification_rejects_shared_and_empty_configuration_before_model_use() {
    use std::os::unix::fs::PermissionsExt;
    let config = Workspace::new();
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["Unexpected request."]);
    for (mode, command, diagnostic) in [(0o644, "touch marker", "0600"), (0o600, " ", "nonempty")] {
        let path = verification_config(&config, &workspace, command);
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        let output = run_with_verification(&config, &workspace, &server, "full");
        assert!(
            !output.status.success() && text(&output).1.contains(diagnostic),
            "{:?}",
            text(&output)
        );
    }
    assert!(server.requests().is_empty());
    assert!(!workspace.path("marker").exists());
}

const FINDING: &str =
    r#"{"findings":[{"severity":"high","path":"lib.rs","line":1,"message":"Off by one"}]}"#;

fn run_review_fix(workspace: &Workspace, server: &FakeAnthropic, success: bool) -> String {
    let report = workspace.path("result");
    let output = noa_code_with_approval(
        server,
        &[
            "exec",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--permissions",
            "full",
            "--model",
            "claude-sonnet-5-5",
            "--review",
            "--review-fix",
            "--review-provider",
            "anthropic",
            "--review-model",
            "claude-opus-5-5",
            "implement count",
        ],
        "",
        Some(&report),
    );
    assert_eq!(output.status.success(), success, "{:?}", text(&output));
    std::fs::read_to_string(report).unwrap()
}

#[test]
fn review_without_fix_only_reports_findings() {
    let workspace = Workspace::new();
    workspace.init_git();
    let server = FakeAnthropic::answering(&["Implemented.", FINDING, "Unexpected retry."]);
    let output = noa_code(
        Some(&server),
        &[
            "exec",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--review",
            "--review-provider",
            "anthropic",
            "implement count",
        ],
        "",
    );
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(text(&output).0.contains("Off by one"));
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn review_fix_sends_locations_and_reviews_the_verified_changes_again() {
    let workspace = Workspace::with_noa_check("#!/bin/sh\ncat lib.rs\n");
    workspace.init_git();
    let server = FakeAnthropic::serving(vec![
        bash_batch(&[("initial", "echo 'const COUNT: usize = 3;' > lib.rs")]),
        reply("Implemented.", "end_turn"),
        reply("Checked.", "end_turn"),
        reply(FINDING, "end_turn"),
        bash_batch(&[("fix", "echo 'const COUNT: usize = 4;' > lib.rs")]),
        reply("Fixed.", "end_turn"),
        reply("Rechecked.", "end_turn"),
        reply(r#"{"findings":[]}"#, "end_turn"),
    ]);
    let report = run_review_fix(&workspace, &server, true);
    assert!(report.contains("Rechecked."), "{report}");
    let requests = server.requests();
    assert_eq!(requests.len(), 8);
    assert_eq!(requests[4]["model"], "claude-sonnet-5-5");
    let feedback = user_texts(&requests[4]).pop().unwrap();
    for part in ["lib.rs", "line", "1", "Off by one"] {
        assert!(feedback.contains(part), "{feedback}");
    }
    for (index, count) in [(3, 3), (7, 4)] {
        assert_eq!(requests[index]["model"], "claude-opus-5-5");
        let review: Value = serde_json::from_str(&user_texts(&requests[index])[0]).unwrap();
        assert_eq!(review["task"], "implement count");
        if index == 3 {
            assert!(review.get("previous_findings").is_none());
        } else {
            assert_eq!(
                review["previous_findings"],
                serde_json::from_str::<Value>(FINDING).unwrap()["findings"]
            );
        }
        let expected = format!("const COUNT: usize = {count};");
        for field in ["diff", "verification"] {
            assert!(
                review[field].as_str().unwrap().contains(&expected),
                "{review}"
            );
        }
    }
}

#[test]
fn review_fix_rejects_unresolved_findings_after_two_attempts() {
    let workspace = Workspace::new();
    workspace.init_git();
    let latest = FINDING.replace("Off by one", "Remaining defect");
    let server = FakeAnthropic::answering(&[
        "Implemented.",
        FINDING,
        "First fix.",
        FINDING,
        "Second fix.",
        &latest,
    ]);
    let report = run_review_fix(&workspace, &server, false);
    assert_eq!(server.requests().len(), 6);
    assert!(report.contains("review fix limit reached"), "{report}");
    let requests = server.requests();
    assert!(
        !user_texts(&requests[2])
            .last()
            .unwrap()
            .contains("A finding recurred")
    );
    assert!(
        user_texts(&requests[4])
            .last()
            .unwrap()
            .contains("A finding recurred")
    );
    assert!(report.contains("Remaining defect"), "{report}");
}

#[test]
fn review_fix_stops_before_another_review_when_verification_fails() {
    let workspace = Workspace::with_noa_check(
        "#!/bin/sh\nif [ -f lib.rs ]; then echo broken-build; exit 1; fi\n",
    );
    workspace.init_git();
    let server = FakeAnthropic::serving(vec![
        reply("Implemented.", "end_turn"),
        reply("Checked.", "end_turn"),
        reply(FINDING, "end_turn"),
        bash_batch(&[("fix", "echo invalid > lib.rs")]),
        reply("Fixed.", "end_turn"),
        reply("Check failed.", "end_turn"),
        reply(r#"{"findings":[]}"#, "end_turn"),
    ]);
    let report = run_review_fix(&workspace, &server, false);
    assert_eq!(server.requests().len(), 6);
    assert!(
        report.contains("required verification did not pass"),
        "{report}"
    );
    assert!(report.contains("broken-build"), "{report}");
    assert!(report.contains("Off by one"), "{report}");
}

#[test]
fn review_fix_preserves_the_last_findings_if_the_next_review_fails() {
    let workspace = Workspace::new();
    workspace.init_git();
    let server = FakeAnthropic::answering(&["Implemented.", FINDING, "Fixed.", "invalid review"]);
    let report = run_review_fix(&workspace, &server, false);
    assert_eq!(server.requests().len(), 4);
    assert!(report.contains("review returned invalid JSON"), "{report}");
    assert!(report.contains("Off by one"), "{report}");
}

#[test]
fn a_review_failure_survives_first_save_and_fork_until_a_new_task() {
    let workspace = Workspace::new();
    workspace.init_git();
    let dir = &workspace.0;
    let server = FakeAnthropic::answering(&["Task answer.", "invalid review", "Recovered."]);
    let session = workspace.path("work.jsonl");
    let fork = workspace.path("copy.jsonl");
    let report = workspace.path("result");
    let initial = noa_code_with_result(
        Some(&server),
        &[
            "repl",
            "--plain",
            "--cwd",
            dir.to_str().unwrap(),
            "--permissions",
            "read-only",
            "--review",
            "--review-provider",
            "anthropic",
        ],
        "task\n/save work.jsonl\n",
        Some(&report),
    );
    assert!(!initial.status.success());
    let failure = std::fs::read_to_string(&report).unwrap();
    assert!(
        failure.contains("review returned invalid JSON"),
        "{failure}"
    );
    let original = std::fs::read(&session).unwrap();
    std::fs::remove_file(&report).unwrap();
    let resumed = noa_code_with_result(
        None,
        &[
            "exec",
            "--resume",
            session.to_str().unwrap(),
            "--session",
            fork.to_str().unwrap(),
        ],
        "",
        Some(&report),
    );
    assert!(
        !resumed.status.success(),
        "review failure became success on resume"
    );
    assert_eq!(std::fs::read_to_string(&report).unwrap(), failure);
    assert_eq!(std::fs::read(&session).unwrap(), original);
    assert_eq!(
        without_session_time(&std::fs::read(&fork).unwrap()),
        without_session_time(&original)
    );
    assert_eq!(server.requests().len(), 2);
    let export = noa_code(None, &["export", fork.to_str().unwrap()], "");
    assert!(export.status.success());
    assert!(text(&export).0.contains("review returned invalid JSON"));
    let listing = noa_code(None, &["sessions", dir.to_str().unwrap()], "");
    assert!(listing.status.success());
    let listed = text(&listing).0;
    for name in ["work.jsonl", "copy.jsonl"] {
        assert!(
            listed
                .lines()
                .any(|line| line.contains(name) && line.contains("review failed")),
            "{listed}"
        );
    }

    let recovered = noa_code(
        Some(&server),
        &["exec", "--resume", fork.to_str().unwrap(), "next task"],
        "",
    );
    assert!(recovered.status.success(), "{}", text(&recovered).1);
    assert!(text(&recovered).0.contains("Recovered."));
    assert_eq!(server.requests().len(), 3);
    assert_eq!(std::fs::read(&session).unwrap(), original);
}

#[test]
fn a_failed_required_check_stays_failed_on_resume_without_rerunning_it() {
    let workspace =
        Workspace::with_noa_check("#!/bin/sh\necho run >> runs\necho check-failed\nexit 1\n");
    let dir = &workspace.0;
    let session = workspace.path("work.jsonl");
    let report = workspace.path("result");
    let server = FakeAnthropic::answering(&["Task answer.", "Check failed.", "Unexpected retry."]);
    let initial = noa_code_with_approval(
        &server,
        &[
            "exec",
            "--cwd",
            dir.to_str().unwrap(),
            "--permissions",
            "full",
            "--session",
            session.to_str().unwrap(),
            "task",
        ],
        "",
        Some(&report),
    );
    assert!(!initial.status.success());
    let failure = std::fs::read_to_string(&report).unwrap();
    assert!(
        failure.contains("required verification did not pass") && failure.contains("check-failed"),
        "{failure}"
    );
    std::fs::remove_file(&report).unwrap();
    let resumed = noa_code_with_result(
        Some(&server),
        &["exec", "--resume", session.to_str().unwrap()],
        "",
        Some(&report),
    );
    assert!(!resumed.status.success());
    assert_eq!(std::fs::read_to_string(&report).unwrap(), failure);
    assert_eq!(std::fs::read_to_string(dir.join("runs")).unwrap(), "run\n");
    assert_eq!(server.requests().len(), 2);
    let requests = server.requests();
    let feedback =
        requests[1]["messages"].as_array().unwrap().last().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap();
    let (_, data) = feedback.split_once("\n\n").unwrap();
    let evidence: Value = serde_json::from_str(data).unwrap();
    assert_eq!(evidence["is_error"], true);
    assert!(
        evidence["output"]
            .as_str()
            .unwrap()
            .contains("check-failed")
    );
}

#[test]
fn an_exhausted_context_after_verification_stays_blocked_with_review_enabled() {
    let workspace = Workspace::with_noa_check("#!/bin/sh\necho verified > runs\n");
    workspace.init_git();
    let dir = &workspace.0;
    let server = FakeAnthropic::serving(vec![
        reply("Task answer.", "end_turn"),
        reply("At the limit.", "model_context_window_exceeded"),
        reply("invalid review", "end_turn"),
        reply("Unexpected follow-up.", "end_turn"),
    ]);
    let session = workspace.path("work.jsonl");
    let report = workspace.path("result");
    let output = noa_code_with_approval(
        &server,
        &[
            "exec",
            "--cwd",
            dir.to_str().unwrap(),
            "--permissions",
            "full",
            "--session",
            session.to_str().unwrap(),
            "--review",
            "--review-provider",
            "anthropic",
            "task",
        ],
        "",
        Some(&report),
    );
    assert!(!output.status.success());
    assert_eq!(
        std::fs::read_to_string(dir.join("runs")).unwrap(),
        "verified\n"
    );
    let listing = noa_code(None, &["sessions", dir.to_str().unwrap()], "");
    assert!(
        text(&listing).0.contains("context full"),
        "{}",
        text(&listing).0
    );
    let before = server.requests().len();
    assert_eq!(before, 3);
    assert!(
        std::fs::read_to_string(&report)
            .unwrap()
            .contains("review returned invalid JSON")
    );
    let resumed = noa_code_with_result(
        Some(&server),
        &["exec", "--resume", session.to_str().unwrap(), "next task"],
        "",
        Some(&report),
    );
    assert!(!resumed.status.success());
    assert!(
        std::fs::read_to_string(&report)
            .unwrap()
            .contains("nothing was sent")
    );
    assert_eq!(server.requests().len(), before);
}
