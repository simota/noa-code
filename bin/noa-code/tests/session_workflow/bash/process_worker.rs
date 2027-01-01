use super::support::BASH_FIXTURE_ID;
use super::support::bash_fixture_output;
use super::support::bash_process_fixture;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::Value;
use std::time::{Duration, Instant};

#[test]
fn bash_process_worker_runs_with_the_original_sandbox_and_environment() {
    let state = Workspace::new();
    let workspace = state.path("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let (child, _owner, directory) = bash_process_fixture(
        &state,
        &workspace,
        BASH_FIXTURE_ID,
        "test -z \"${ANTHROPIC_API_KEY:-}\" && test -z \"${AWS_BEARER_TOKEN_BEDROCK:-}\" && \
         test -z \"${ANTHROPIC_AWS_API_KEY:-}\" && \
         test -z \"${ANTHROPIC_IDENTITY_TOKEN:-}\" && \
         test -z \"${ANTHROPIC_IDENTITY_TOKEN_FILE:-}\" && \
         test -z \"${ANTHROPIC_FOUNDRY_API_KEY:-}\" && \
         test -z \"${ANTHROPIC_FOUNDRY_AUTH_TOKEN:-}\" && \
         test -z \"${ANTHROPIC_AUTH_TOKEN:-}${CLAUDE_CODE_OAUTH_TOKEN:-}\" && \
         printf '%s-%s' \"$NOA_FIXTURE_PREFIX\" \"$NOA_FIXTURE_SUFFIX\" | tee inside; \
         touch ../noa-sandbox-denied",
    );
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(
        std::fs::read_to_string(workspace.join("inside")).unwrap(),
        "prefix-suffix"
    );
    let report: Value =
        serde_json::from_reader(std::fs::File::open(directory.join("result")).unwrap()).unwrap();
    assert_eq!(report["is_error"], true);
    assert!(
        report["content"]
            .as_str()
            .unwrap()
            .contains("noa-sandbox-denied")
    );
    assert!(
        std::fs::read_to_string(bash_fixture_output(&state, BASH_FIXTURE_ID))
            .unwrap()
            .contains("prefix-suffix")
    );
    assert!(!state.path("noa-sandbox-denied").exists());
}

#[test]
fn bash_process_worker_stops_the_command_when_its_owner_is_gone() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (mut child, owner, directory) = bash_process_fixture(
        &state,
        &workspace.0,
        BASH_FIXTURE_ID,
        "touch started; while [ ! -e release ]; do sleep 0.02; done; touch finished",
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !workspace.path("started").is_file() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "worker exited before starting Bash"
        );
        assert!(Instant::now() < deadline, "worker did not start Bash");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(owner);
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "worker did not exit when its owner left"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(child.wait_with_output().unwrap().status.success());
    assert!(!directory.exists());
    assert!(!workspace.path("finished").exists());
}

fn decide_bash_worker_timeout(decision: &str) -> Value {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (mut child, _owner, directory) = bash_process_fixture(
        &state,
        &workspace.0,
        BASH_FIXTURE_ID,
        "printf started; while [ ! -e release ]; do sleep .02; done; printf finished",
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !directory.join("timeout-request").is_file() {
        assert!(child.try_wait().unwrap().is_none());
        assert!(
            Instant::now() < deadline,
            "the worker did not ask for a timeout decision"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::File::create(directory.join(decision)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() && !directory.join("result").is_file() {
        if decision == "timeout-continue" {
            std::fs::write(workspace.path("release"), "").unwrap();
        }
        assert!(
            Instant::now() < deadline,
            "the worker did not apply the timeout decision"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    serde_json::from_reader(std::fs::File::open(directory.join("result")).unwrap()).unwrap()
}

#[test]
fn bash_process_worker_applies_the_owners_timeout_stop() {
    let result = decide_bash_worker_timeout("timeout-stop");
    assert_eq!(result["is_error"], true);
    assert_eq!(
        result["content"],
        "timed out after 1s and was killed\nstarted"
    );
}

#[test]
fn bash_process_worker_continues_after_the_owner_backgrounds_it_at_timeout() {
    let result = decide_bash_worker_timeout("timeout-continue");
    assert_eq!(result["is_error"], false);
    assert_eq!(result["content"], "exit: 0\nstartedfinished");
}
