use super::support::eval_context_workspace;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::session_fixtures::advisor_pairing_error;
use serde_json::{Value, json};
use std::process::Output;

#[test]
fn plugin_eval_first_authentication_failure_writes_partial_results() {
    let server = FakeAnthropic::serving(vec![eval_auth_rejection(), reply("done", "end_turn")]);
    let (output, report) = eval_auth_suite(&server, "2");
    assert_eq!(output.status.code(), Some(2), "{:?}", text(&output));
    assert_eq!(report["partial"], true);
    assert_eq!(report["partialReason"], "auth_failed");
    let runs = report["cases"][0]["arms"]["with"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["score"], 0.0);
    assert_eq!(runs[0]["error"], "Eval model authentication failed");
    assert_eq!(runs[0]["graders"], json!([]));
    assert_eq!(runs[0]["skippedPaidGraders"], false);
    assert!(!report.to_string().contains("fixture rejection detail"));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn plugin_eval_later_authentication_failure_scores_zero_and_continues() {
    let server = FakeAnthropic::serving(vec![
        reply("done", "end_turn"),
        eval_auth_rejection(),
        reply("done", "end_turn"),
    ]);
    let (output, report) = eval_auth_suite(&server, "3");
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    assert_eq!(report["partial"], false);
    assert!(report.get("partialReason").is_none());
    let runs = report["cases"][0]["arms"]["with"].as_array().unwrap();
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0]["score"], 1.0);
    assert_eq!(runs[1]["score"], 0.0);
    assert_eq!(runs[1]["error"], "Eval model authentication failed");
    assert_eq!(runs[2]["score"], 1.0);
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn plugin_eval_excludes_api_errors_from_ablation_comparisons() {
    let workspace = eval_context_workspace(&[
        ("evals/first/prompt.md", "---\nruns: 1\n---\nSay done."),
        (
            "evals/first/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        ("evals/second/prompt.md", "---\nruns: 1\n---\nSay done."),
        (
            "evals/second/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    let server = FakeAnthropic::serving(vec![
        reply("done", "end_turn"),
        advisor_pairing_error("fixture-model"),
        reply("done", "end_turn"),
        reply("done", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args(["plugin", "eval", ".", "--trust-plugin", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["partial"], false);
    assert_eq!(report["aggregates"]["casesPassed"], 2);
    let first = &report["cases"][0];
    let run = &first["arms"]["without"][0];
    assert_eq!(run["score"], 0.0);
    assert_eq!(run["graders"], json!([]));
    for field in ["baselineScore", "scoreWithout", "passRateWithout", "delta"] {
        assert!(first["aggregates"].get(field).is_none(), "{field}");
    }
    assert_eq!(run["error"], "Eval model API error: invalid_request");
    assert_eq!(report["cases"][1]["aggregates"]["delta"], 0.0);
    assert_eq!(report["aggregates"]["meanDelta"], 0.0);
    assert!(text(&output).1.contains("1 run ended on an API error"));
    assert_eq!(server.requests().len(), 4);
}

fn eval_auth_rejection() -> String {
    let body = r#"{"type":"error","error":{"type":"authentication_error","message":"fixture rejection detail"}}"#;
    format!(
        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn eval_auth_suite(server: &FakeAnthropic, runs: &str) -> (Output, Value) {
    let workspace = eval_context_workspace(&[
        ("evals/check/prompt.md", "Say done."),
        (
            "evals/check/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    let output = noa_code_command(Some(server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--ablation",
            "none",
            "--runs",
            runs,
            "--output-dir",
            "report",
            "--json",
            "results.json",
        ])
        .output()
        .unwrap();
    let json = std::fs::read(workspace.path("results.json")).unwrap();
    assert_eq!(
        json,
        std::fs::read(workspace.path("report/aggregate-result.json")).unwrap()
    );
    (output, serde_json::from_slice(&json).unwrap())
}
