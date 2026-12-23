use super::support::noa_code_with_approval;
use crate::support::cli::noa_code;
use crate::support::cli::private;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::workspace::Workspace;
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[test]
fn diff_shows_tracked_and_untracked_changes_without_a_model_request() {
    let workspace = Workspace::new();
    let repo = workspace.path("repo");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .current_dir(&repo)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "-q"]);
    std::fs::write(repo.join("lib.rs"), "old line\n").unwrap();
    git(&["add", "lib.rs"]);
    git(&["commit", "-qm", "fixture"]);
    let server = FakeAnthropic::answering(&[]);
    let repo_arg = repo.to_str().unwrap();
    let args = [
        "repl",
        "--plain",
        "--cwd",
        repo_arg,
        "--permissions",
        "read-only",
    ];

    let clean = noa_code(Some(&server), &args, "/diff\n");
    assert!(clean.status.success(), "{}", text(&clean).1);
    assert!(text(&clean).0.contains("No changes against HEAD"));

    std::fs::write(repo.join("lib.rs"), "new line\n").unwrap();
    std::fs::write(repo.join("added.rs"), "fresh\n").unwrap();
    std::fs::write(repo.join("-"), "dash file body\n").unwrap();
    let changed = noa_code(Some(&server), &args, "/diff\n");
    let (stdout, stderr) = text(&changed);
    assert!(changed.status.success(), "{stderr}");
    for expected in [
        "-old line",
        "+new line",
        "+++ b/added.rs",
        "+fresh",
        "+dash file body",
    ] {
        assert!(stdout.contains(expected), "{expected:?}\n{stdout}");
    }
    assert!(server.requests().is_empty());
}

#[test]
fn diff_works_before_the_first_commit_and_ignores_forced_colour() {
    let workspace = Workspace::new();
    let repo = workspace.path("repo");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "-q"]);
    git(&["config", "color.ui", "always"]);
    std::fs::write(repo.join("staged.rs"), "first line\n").unwrap();
    git(&["add", "staged.rs"]);
    std::fs::write(repo.join("staged.rs"), "first line\nsecond line\n").unwrap();
    std::fs::write(repo.join("untracked.rs"), "fresh\n").unwrap();
    let server = FakeAnthropic::answering(&[]);
    let args = [
        "repl",
        "--plain",
        "--cwd",
        repo.to_str().unwrap(),
        "--permissions",
        "read-only",
    ];
    let output = noa_code(Some(&server), &args, "/diff\n");
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("Cannot show changes"), "{stderr}");
    for expected in [
        "+++ b/staged.rs",
        "\n+first line\n+second line\n",
        "+++ b/untracked.rs",
        "\n+fresh\n",
    ] {
        assert!(stdout.contains(expected), "{expected:?}\n{stdout}");
    }
    assert!(
        !stdout.contains('\u{1b}') && !stdout.contains("[32m"),
        "{stdout}"
    );
    std::fs::write(
        repo.join(".git/HEAD"),
        "0123456789012345678901234567890123456789\n",
    )
    .unwrap();
    let broken = noa_code(Some(&server), &args, "/diff\n");
    let (stdout, stderr) = text(&broken);
    assert!(stderr.contains("Cannot show changes"), "{stderr}");
    assert!(!stdout.contains("+fresh"), "{stdout}");
    assert!(server.requests().is_empty());
}

#[test]
fn automatic_checks_include_committed_changes_while_manual_diff_uses_head() {
    for base in ["unborn", "existing"] {
        let workspace = Workspace::with_noa_check(
            r"#!/bin/sh
set -eu
printf '#%s\n' '[ignore]' > change.rs
git add -- change.rs
git commit -qm change
",
        );
        workspace.init_git();
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
        ] {
            workspace.git(&["config", "--local", key, value]);
        }
        std::fs::write(workspace.path(".git/info/exclude"), "scripts/verify.sh\n").unwrap();
        if base == "existing" {
            std::fs::write(workspace.path("change.rs"), "original line\n").unwrap();
            workspace.git(&["add", "change.rs"]);
            workspace.git(&["commit", "-qm", "base"]);
        }
        let server = FakeAnthropic::answering(&["Task answer.", "Verified.", r#"{"findings":[]}"#]);
        let output = noa_code_with_approval(
            &server,
            &[
                "repl",
                "--plain",
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--permissions",
                "full",
                "--review",
                "--review-provider",
                "anthropic",
            ],
            "make the change\n/diff\n/review\n",
            None,
        );
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{base}: {stderr}");
        assert!(
            stdout
                .lines()
                .any(|line| line.ends_with("No changes against HEAD")),
            "{stdout}"
        );
        assert!(
            stdout.contains("No changes against HEAD to review"),
            "{stdout}"
        );
        let requests = server.requests();
        assert_eq!(requests.len(), 3);
        let review: Value = serde_json::from_str(&user_texts(&requests[2])[0]).unwrap();
        let diff = review["diff"].as_str().unwrap();
        assert!(diff.contains("+++ b/change.rs"), "{base}: {diff:?}");
        assert!(diff.contains(concat!("+#", "[ignore]")), "{diff}");
        assert_eq!(diff.contains("-original line"), base == "existing");
        assert!(
            stderr.contains("Added test or lint suppressions"),
            "{base}: {stderr}"
        );
    }
}

#[test]
fn automatic_review_resumes_the_original_changes_and_resets_for_a_new_task() {
    let workspace = Workspace::with_noa_check(
        r"#!/bin/sh
set -eu
if [ ! -f committed.rs ]; then
    printf 'reviewed-change\n#%s\n' '[ignore]' > committed.rs
    git add -- committed.rs
    git -c user.name=Test -c user.email=test@example.invalid -c commit.gpgsign=false -c core.hooksPath=/dev/null commit -qm change
    echo pending-change > pending.rs
fi
",
    );
    workspace.init_git();
    std::fs::write(workspace.path("private-at-start"), "preexisting").unwrap();
    let logs = Workspace::new();
    let session = logs.path("work.jsonl");
    let session = session.to_str().unwrap();
    let args = ["exec", "--review", "--review-provider", "anthropic"];
    let mut initial_args = args.to_vec();
    initial_args.extend([
        "--cwd",
        workspace.0.to_str().unwrap(),
        "--permissions",
        "full",
        "--session",
        session,
        "first task",
    ]);
    let interrupted = FakeAnthropic::serving(vec![
        reply("Run verification.", "end_turn"),
        "HTTP/1.1 400 Bad Request\r\nContent-Length: 13\r\nConnection: close\r\n\r\nfixture error"
            .into(),
    ]);
    let first = noa_code_with_approval(&interrupted, &initial_args, "", None);
    assert!(!first.status.success());
    assert!(
        text(&first).1.contains("fixture error"),
        "{:?}",
        text(&first)
    );
    workspace.git(&["cat-file", "-e", "HEAD:committed.rs"]);
    let attempted = interrupted.requests();
    assert_eq!(attempted.len(), 2);

    let sibling = workspace.path("sibling.log");
    std::fs::copy(session, &sibling).unwrap();
    assert!(private(&sibling));
    let data = workspace.path("project-data.jsonl");
    std::fs::write(&data, "{\"version\":1,\"name\":\"ordinary data\"}\n").unwrap();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut previous = PathBuf::from(session);
    for name in ["first-copy.jsonl", "second-copy.jsonl"] {
        let copy = workspace.path(name);
        let interrupted_again = FakeAnthropic::serving(vec![
            "HTTP/1.1 400 Bad Request\r\nContent-Length: 13\r\nConnection: close\r\n\r\nfixture error"
                .into(),
        ]);
        let mut copy_args = args.to_vec();
        copy_args.extend([
            "--resume",
            previous.to_str().unwrap(),
            "--session",
            copy.to_str().unwrap(),
        ]);
        let source = std::fs::read(&previous).unwrap();
        let stopped = noa_code(Some(&interrupted_again), &copy_args, "");
        assert!(!stopped.status.success());
        assert!(text(&stopped).1.contains("fixture error"));
        assert_eq!(std::fs::read(previous).unwrap(), source);
        assert!(std::fs::read(&copy).unwrap().starts_with(&source));
        previous = copy;
    }

    let fork = workspace.path("fork.jsonl");
    let mut resumed_args = args.to_vec();
    resumed_args.extend([
        "--resume",
        previous.to_str().unwrap(),
        "--session",
        fork.to_str().unwrap(),
    ]);
    let resume = FakeAnthropic::answering(&["Continue.", "Verified.", r#"{"findings":[]}"#]);
    let out = noa_code(Some(&resume), &resumed_args, "");
    assert!(out.status.success(), "{}", text(&out).1);
    assert!(text(&out).1.contains("Added test or lint suppressions"));
    let requests = resume.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0]["messages"], attempted[1]["messages"]);
    let review: Value = serde_json::from_str(&user_texts(&requests[2])[0]).unwrap();
    let diff = review["diff"].as_str().unwrap();
    assert!(
        diff.contains("+{\"version\":1,\"name\":\"ordinary data\"}"),
        "{diff}"
    );
    assert!(
        !diff.contains("sibling.log"),
        "sibling's private session included in review"
    );
    for request in attempted.iter().chain(&requests) {
        let mut request = request.clone();
        for message in request["messages"].as_array_mut().unwrap() {
            if let Some(blocks) = message["content"].as_array_mut() {
                blocks.retain(|block| {
                    !block["text"]
                        .as_str()
                        .is_some_and(|text| text.starts_with("<git_status_snapshot>\n"))
                });
            }
        }
        assert!(!request.to_string().contains("private-at-start"));
    }
    assert!(diff.contains("+reviewed-change"), "resumed diff: {diff:?}");
    assert!(diff.contains("+pending-change"), "resumed diff: {diff:?}");
    assert!(!diff.contains("fork.jsonl"), "session included in review");
    assert!(
        !diff.contains("first-copy.jsonl") && !diff.contains("second-copy.jsonl"),
        "earlier fork included in review"
    );

    let mut next_args = args.to_vec();
    next_args.extend(["--resume", fork.to_str().unwrap(), "second task"]);
    let next = FakeAnthropic::answering(&["Next answer.", "Verified.", r#"{"findings":[]}"#]);
    let out = noa_code(Some(&next), &next_args, "");
    assert!(out.status.success(), "{}", text(&out).1);
    assert!(!text(&out).1.contains("Added test or lint suppressions"));
    let requests = next.requests();
    assert_eq!(requests.len(), 3);
    let review: Value = serde_json::from_str(&user_texts(&requests[2])[0]).unwrap();
    assert_eq!(review["diff"], "");
}

#[test]
fn review_on_demand_attaches_findings_to_the_next_prompt() {
    let workspace = Workspace::new();
    let repo = workspace.path("repo");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .current_dir(&repo)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "-q"]);
    std::fs::write(repo.join("lib.rs"), "old line\n").unwrap();
    git(&["add", "lib.rs"]);
    git(&["commit", "-qm", "fixture"]);
    let repo_arg = repo.to_str().unwrap();
    let plain = [
        "repl",
        "--plain",
        "--cwd",
        repo_arg,
        "--permissions",
        "read-only",
    ];

    let idle = FakeAnthropic::answering(&[]);
    let output = noa_code(Some(&idle), &plain, "/review\n");
    let (_, stderr) = text(&output);
    assert!(stderr.contains("Cannot start the reviewer: "), "{stderr}");
    let mut args = plain.to_vec();
    args.extend(["--review-provider", "anthropic"]);
    let output = noa_code(Some(&idle), &args, "/review\n");
    assert!(
        text(&output)
            .0
            .contains("No changes against HEAD to review")
    );
    assert!(idle.requests().is_empty());

    std::fs::write(repo.join("lib.rs"), "new line\n").unwrap();
    let findings =
        r#"{"findings":[{"severity":"high","path":"lib.rs","line":1,"message":"Off by one"}]}"#;
    let server = FakeAnthropic::answering(&[findings, "Fixed."]);
    let session = workspace.path("reviewed.jsonl");
    args.extend(["--session", session.to_str().unwrap()]);
    let output = noa_code(Some(&server), &args, "/review\nfix them\n");
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("Review findings\n["), "{stdout}");
    assert!(stdout.contains("These findings will be attached to your next prompt."));
    assert!(stdout.contains("Fixed."));

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].get("cache_control").is_none());
    assert_eq!(
        requests[0]["system"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert_eq!(requests[1]["cache_control"]["type"], "ephemeral");
    let review = requests[0].to_string();
    assert!(review.contains("Review the code diff"), "{review}");
    assert!(review.contains("+new line"), "{review}");
    assert!(review.contains("Review the workspace changes"), "{review}");
    let sent = user_texts(&requests[1]);
    let prompt = sent.last().unwrap();
    assert!(prompt.contains("fix them\n\n<review_findings"), "{prompt}");
    assert!(prompt.contains("\"message\": \"Off by one\""), "{prompt}");
    assert!(prompt.ends_with("</review_findings>"), "{prompt}");

    let exported = noa_code(None, &["export", session.to_str().unwrap()], "");
    let transcript = text(&exported).0;
    assert!(
        transcript.contains("## Task 1\n\nfix them\n"),
        "{transcript}"
    );
    assert!(transcript.contains("### Review findings sent with this task"));
    assert!(transcript.contains("Off by one"));
}
