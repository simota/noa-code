use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use std::time::{Duration, Instant};

#[test]
fn background_extra_body_reads_the_dispatching_environment() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "63b70d0b-6502-4571-9fdf-4b77511dd810";
    let command = || offline_command(&state, &workspace);
    let malformed = r#"{"fixture":"invalid-extra-body-marker""#;
    let started = command()
        .env("CLAUDE_CODE_EXTRA_BODY", malformed)
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "Run the model request",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run = std::fs::read_to_string(job.join("current")).unwrap();
    let diagnostics = job.join(format!("run-{run}/diagnostics"));
    let deadline = Instant::now() + Duration::from_secs(5);
    let diagnostic = loop {
        let stderr = std::fs::read_to_string(&diagnostics).unwrap();
        if stderr.contains("CLAUDE_CODE_EXTRA_BODY must be a JSON object")
            && stderr.contains("cannot build request")
        {
            break stderr;
        }
        assert!(Instant::now() < deadline, "{stderr}");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(!diagnostic.contains("invalid-extra-body-marker"));
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}
