use super::support::append_torn_tail;
use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::bash_batch;
use crate::support::workspace::Workspace;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn a_killed_process_preserves_completed_tool_results_on_resume_and_fork() {
    let workspace = Workspace::new();
    let session = workspace.path("crash.jsonl");
    let fork = workspace.path("fork.jsonl");
    let started = workspace.path("started");
    let initial = FakeAnthropic::serving(vec![bash_batch(&[
        (
            "done",
            "printf 'once\\n' >> effects; printf 'confirmed output\\n'",
        ),
        (
            "active",
            "printf 'once\\n' >> started; for ((i=0; i<400; i++)); do [[ -f release ]] && exit; sleep 0.05; done",
        ),
        ("queued", "printf 'must not run\\n' >> effects"),
    ])]);
    let mut child = noa_code_command(Some(&initial), None)
        .args([
            "exec",
            "--permissions",
            "full",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--session",
            session.to_str().unwrap(),
            "run the batch",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !started.is_file() && Instant::now() < deadline && child.try_wait().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let killed = child.wait_with_output().unwrap();
    std::fs::write(workspace.path("release"), "").unwrap();
    assert!(
        started.is_file(),
        "second command did not start: {}",
        text(&killed).1
    );
    assert!(!killed.status.success());
    assert_eq!(initial.requests().len(), 1);
    let complete_prefix = std::fs::read(&session).unwrap();
    append_torn_tail(&session);
    let original = std::fs::read(&session).unwrap();
    for destination in [Some(&fork), None] {
        let server = FakeAnthropic::answering(&["Resumed after the batch."]);
        let mut args = vec!["exec", "--resume", session.to_str().unwrap()];
        if let Some(path) = destination {
            args.extend(["--session", path.to_str().unwrap()]);
        }
        let resumed = noa_code(Some(&server), &args, "");
        assert!(resumed.status.success(), "{}", text(&resumed).1);
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        let results = requests[0]["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_array()
            .unwrap();
        assert_eq!(results.len(), 3);
        assert_eq!(results[0]["tool_use_id"], "done");
        assert!(
            results[0]["content"]
                .to_string()
                .contains("confirmed output"),
            "{results:?}"
        );
        assert_ne!(results[0]["is_error"], true);
        assert_eq!(results[1]["tool_use_id"], "active");
        assert_eq!(results[1]["is_error"], true);
        assert!(
            results[1]["content"]
                .to_string()
                .contains("effects are unknown")
        );
        assert_eq!(results[2]["tool_use_id"], "queued");
        assert_eq!(results[2]["is_error"], true);
        assert!(results[2]["content"].to_string().contains("not started"));
        let resumed_path = destination.unwrap_or(&session);
        assert!(
            std::fs::read(resumed_path)
                .unwrap()
                .starts_with(&complete_prefix)
        );
        if destination.is_some() {
            assert_eq!(std::fs::read(&session).unwrap(), original);
        }
        let reopened = noa_code(
            None,
            &["exec", "--resume", resumed_path.to_str().unwrap()],
            "",
        );
        assert!(reopened.status.success(), "{}", text(&reopened).1);
        assert!(text(&reopened).0.contains("Resumed after the batch."));
    }
    assert_eq!(
        std::fs::read_to_string(workspace.path("effects")).unwrap(),
        "once\n"
    );
    assert_eq!(std::fs::read_to_string(started).unwrap(), "once\n");
}
