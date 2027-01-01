use super::support::eval_context_workspace;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::reply_with_usage;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

#[test]
fn plugin_eval_reports_candidate_and_judge_costs_per_run() {
    let workspace = eval_context_workspace(&[
        (
            "evals/basic/prompt.md",
            "---\nruns: 1\n---\nRun the basic case.",
        ),
        (
            "evals/basic/graders/answer.md",
            "---\ntype: regex\npattern: '^expected$'\n---\n",
        ),
        (
            "evals/graded/prompt.md",
            "---\nruns: 1\n---\nRun the judged case.",
        ),
        (
            "evals/graded/graders/answer.md",
            "---\ntype: llm\n---\nDecide whether the response is acceptable.",
        ),
    ]);
    let server = FakeAnthropic::serving_requests(
        5,
        |request| {
            let messages = request["messages"].to_string();
            let answer = match messages.as_str() {
                value if value.contains("Grade the evidence against") => "PASS",
                value if value.contains("Run the basic case.") => "Unexpected result",
                _ => "Judged response",
            };
            reply_with_usage(
                answer,
                "end_turn",
                json!({"input_tokens": 2000, "output_tokens": 100}),
            )
        },
        || {},
    );
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--ablation",
            "none",
            "--concurrency",
            "2",
            "--keep-temp",
            "--model",
            "sonnet",
            "--judge-model",
            "haiku",
            "--json",
        ])
        .output()
        .unwrap();
    let retained = unseal_eval_workspaces(&output);
    assert_eq!(retained.len(), 2);
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let basic = &report["cases"][0]["arms"]["with"][0];
    let graded = &report["cases"][1]["arms"]["with"][0];
    assert_eq!(basic["turns"], 1);
    assert_eq!(graded["turns"], 1);
    assert_eq!(basic["passed"], false);
    assert_eq!(graded["passed"], true);
    assert_eq!(basic["judgeCostUsd"], 0.0);
    let candidate = basic["costUsd"].as_f64().unwrap();
    let judged_candidate = graded["costUsd"].as_f64().unwrap();
    let judge_cost = graded["judgeCostUsd"].as_f64().unwrap();
    assert!(
        candidate > 0.0 && judged_candidate > 0.0 && judge_cost > 0.0,
        "candidate costs {candidate}, {judged_candidate}, judge cost {judge_cost}"
    );
    let total = report["costUsd"].as_f64().unwrap();
    assert!((total - candidate - judged_candidate - judge_cost).abs() < 1e-10);
    assert_eq!(report["aggregates"]["overallPassRate"], 0.5);
    assert_eq!(report["suite"]["concurrency"], 2);
    assert_eq!(report["suite"]["modelOverride"], "sonnet");
    assert_eq!(report["suite"]["judgeModel"], "haiku");
    assert!(report["startedAt"].as_str().unwrap().ends_with('Z'));
    for (run, phrase) in [(basic, "Unexpected result"), (graded, "Judged response")] {
        assert!(run["startedAt"].as_str().unwrap().ends_with('Z'));
        assert!(run["durationSeconds"].as_f64().unwrap() > 0.0);
        let path = Path::new(run["tracePath"].as_str().unwrap());
        assert!(
            retained
                .iter()
                .any(|(directory, _)| path.starts_with(&directory.0))
        );
        let trace = std::fs::read_to_string(path).unwrap();
        assert!(trace.contains(phrase));
        assert!(!trace.contains("Grade the evidence against"));
    }
}

#[test]
fn plugin_eval_reports_grader_configurations_and_observed_evidence() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/case.yaml",
            "schema_version: '1.1'\nname: check\nruns: 1\ngraders:\n  - name: summary\n    type: regex\n    pattern: '^done$'\n    flags: i\n    match: 'count:1'\n",
        ),
        ("evals/check/prompt.md", "Write and review result.txt."),
        (
            "evals/check/graders/count.md",
            "---\ntype: tool_used\ntool: Write\ninput_match: 'result[.]txt'\nmin: 1\nmax: 1\n---\n",
        ),
        (
            "evals/check/graders/file.md",
            "---\ntype: file_exists\npath: '*.txt'\n---\n",
        ),
        (
            "evals/check/graders/order.md",
            "---\ntype: tool_order\nbefore: Read\nafter: {tool: Write, input_match: 'result[.]txt'}\n---\n",
        ),
    ]);
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "write",
            "write",
            json!({"path":"result.txt","content":"Fixture output remains in the workspace"}),
        )]),
        tool_batch([("read", "read", json!({"path":"result.txt"}))]),
        reply("Done", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--ablation",
            "none",
            "--threshold",
            "0.75",
            "--allow-tools",
            "Write",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let case = &report["cases"][0];
    assert_eq!(case["dir"], "evals/check");
    assert_eq!(case["source"], "mixed");
    let definitions = case["graders"].as_array().unwrap();
    let config = |name: &str| {
        let definition = definitions.iter().find(|g| g["name"] == name).unwrap();
        &definition["config"]
    };
    assert_eq!(
        *config("summary"),
        json!({"pattern":"^done$","flags":"i","match":"count:1","target":"last_message"})
    );
    assert_eq!(
        *config("count"),
        json!({"tool":"Write","input_match":"result[.]txt","min":1,"max":1})
    );
    assert_eq!(*config("file"), json!({"path":"*.txt","exists":true}));
    assert_eq!(
        *config("order"),
        json!({"before":{"tool":"Read"},"after":{"tool":"Write","input_match":"result[.]txt"}})
    );
    let run = &case["arms"]["with"][0];
    assert_eq!(run["score"], 0.75);
    let verdicts = run["graders"].as_array().unwrap();
    let verdict = |name: &str| verdicts.iter().find(|g| g["name"] == name).unwrap();
    assert_eq!(verdict("summary")["evidence"]["matches"], 1);
    assert_eq!(
        verdict("count")["explanation"],
        "Write called 1x (expected 1..1)"
    );
    assert_eq!(verdict("count")["evidence"]["calls"], 1);
    assert_eq!(verdict("file")["evidence"]["paths"], json!(["result.txt"]));
    assert_eq!(verdict("order")["passed"], false);
    assert_eq!(
        verdict("order")["evidence"],
        json!({"beforeIndex":1,"afterIndex":0})
    );
    assert!(
        !text(&output)
            .0
            .contains("Fixture output remains in the workspace")
    );
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn plugin_eval_keeps_judge_evidence_when_the_cost_ceiling_stops_voting() {
    let workspace = eval_context_workspace(&[
        ("evals/check/prompt.md", "---\nruns: 1\n---\nSay done."),
        (
            "evals/check/graders/judge.md",
            "---\ntype: llm\n---\nPass a completed answer.",
        ),
    ]);
    let server = FakeAnthropic::serving(vec![
        reply("done", "end_turn"),
        reply_with_usage(
            "PASS",
            "end_turn",
            json!({"input_tokens": 2000, "output_tokens": 100}),
        ),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--ablation",
            "none",
            "--judge-model",
            "haiku",
            "--max-cost-usd",
            "0.00000001",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["partialReason"], "cost_ceiling");
    let run = &report["cases"][0]["arms"]["with"][0];
    assert_eq!(run["skippedPaidGraders"], true);
    assert_eq!(run["score"], 0.0);
    let grader = &run["graders"][0];
    assert_eq!(grader["passed"], false);
    assert_eq!(grader["evidence"]["votes"], json!(["PASS"]));
    assert_eq!(grader["evidence"]["requiredPasses"], 2);
    assert!(
        grader["explanation"]
            .as_str()
            .unwrap()
            .contains("Cost ceiling")
    );
    assert_eq!(server.requests().len(), 2);

    let limited = FakeAnthropic::serving(vec![
        reply("done", "end_turn"),
        reply_with_usage(
            "PASS",
            "end_turn",
            json!({"input_tokens": 2000, "output_tokens": 100}),
        ),
    ]);
    let summary = noa_code_command(Some(&limited), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--ablation",
            "none",
            "--max-cost-usd",
            "0.00000001",
        ])
        .output()
        .unwrap();
    assert!(
        text(&summary)
            .0
            .contains("Evaluation stopped at the cost ceiling."),
        "{:?}",
        text(&summary)
    );
}

#[test]
fn plugin_eval_keep_temp_reports_both_arms_without_polluting_json() {
    let workspace = eval_context_workspace(&[
        ("evals/check/prompt.md", "---\nruns: 1\n---\nSay done."),
        (
            "evals/check/case.yaml",
            "schema_version: '1.1'\nname: check\ncontext:\n  scaffold_script: setup.sh\n",
        ),
        (
            "evals/check/setup.sh",
            "printf 'retained run' > artifact.txt\nprintf 'retained home' > \"$HOME/home.txt\"\nprintf 'retained temp' > \"$TMPDIR/temp.txt\"\n",
        ),
        (
            "evals/check/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    let server = FakeAnthropic::answering(&["done", "done"]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--scaffold",
            "--keep-temp",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["aggregates"]["casesPassed"], 1);
    let retained = unseal_eval_workspaces(&output);
    assert_eq!(retained.len(), 2, "{:?}", text(&output));
    assert_ne!(retained[0].1, retained[1].1);
    for (directory, path) in retained {
        assert_eq!(
            std::fs::read_to_string(path.join("artifact.txt")).unwrap(),
            "retained run"
        );
        assert_eq!(
            std::fs::read_to_string(directory.path("sealed/home/home.txt")).unwrap(),
            "retained home"
        );
        assert_eq!(
            std::fs::read_to_string(directory.path("sealed/tmp/temp.txt")).unwrap(),
            "retained temp"
        );
    }
}

fn unseal_eval_workspaces(output: &Output) -> Vec<(Workspace, PathBuf)> {
    text(output)
        .1
        .lines()
        .filter_map(|line| line.split_once(" kept workspace: "))
        .map(|(_, path)| {
            let path = PathBuf::from(path);
            let sealed = path.parent().unwrap();
            assert!(sealed.ends_with("sealed"), "{}", path.display());
            let base = sealed.parent().unwrap();
            let mode = |path| {
                std::fs::symlink_metadata(path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777
            };
            let original_modes = (mode(base), mode(sealed));
            for path in [base, sealed] {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            let base = Workspace(base.to_owned());
            assert_eq!(original_modes, (0o500, 0));
            (base, path)
        })
        .collect()
}

#[test]
fn plugin_eval_retains_failed_scaffolds_only_with_keep_temp() {
    let workspace = eval_context_workspace(&[
        ("evals/check/prompt.md", "---\nruns: 1\n---\nSay done."),
        (
            "evals/check/case.yaml",
            "schema_version: '1.1'\nname: check\ncontext: {scaffold_script: setup.sh}\n",
        ),
        (
            "evals/check/setup.sh",
            "printf 'unexpected fixture state' > artifact.txt\nexit 7\n",
        ),
        (
            "evals/check/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    let temp = workspace.path("temp");
    std::fs::create_dir(&temp).unwrap();
    let run = |extra: &[&str]| {
        let output = noa_code_command(None, None)
            .env("TMPDIR", &temp)
            .current_dir(&workspace.0)
            .args([
                "plugin",
                "eval",
                ".",
                "--trust-plugin",
                "--ablation",
                "none",
                "--scaffold",
                "--json",
            ])
            .args(extra)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        let trial = &report["cases"][0]["arms"]["with"][0];
        assert!(trial["error"].as_str().unwrap().contains("exit status: 7"));
        assert_eq!(trial["tracePath"], "");
        output
    };
    let discarded = run(&[]);
    assert!(unseal_eval_workspaces(&discarded).is_empty());
    assert!(std::fs::read_dir(&temp).unwrap().next().is_none());

    let kept = run(&["--keep-temp"]);
    let retained = unseal_eval_workspaces(&kept);
    assert_eq!(retained.len(), 1, "{:?}", text(&kept));
    assert_eq!(
        std::fs::read_to_string(retained[0].1.join("artifact.txt")).unwrap(),
        "unexpected fixture state"
    );
}

#[test]
fn plugin_eval_aborts_on_a_mock_input_mismatch_before_the_model_can_retry() {
    let workspace = Workspace::new();
    for dir in [
        ".claude-plugin",
        "evals/check/graders",
        "evals/mocks/inventory",
    ] {
        std::fs::create_dir_all(workspace.path(dir)).unwrap();
    }
    std::fs::write(
        workspace.path(".claude-plugin/plugin.json"),
        r#"{"name":"shop","mcpServers":{"inventory":{"command":"unused"}}}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/check/prompt.md"),
        "---\nruns: 1\ntimeout_seconds: 15\n---\nCheck the item.\n",
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/check/graders/response.md"),
        "---\ntype: regex\npattern: done\n---\n",
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/mocks/inventory/lookup.md"),
        "---\nexpect:\n  item.color: [blue, red]\n---\nFound item\n",
    )
    .unwrap();
    let name = "mcp__plugin_shop_inventory__lookup";
    let server = FakeAnthropic::serving_requests(
        2,
        move |request| {
            if request["messages"].to_string().contains("tool_result") {
                reply("done", "end_turn")
            } else {
                tool_batch([("lookup", name, json!({"item":{"color":"green"}}))])
            }
        },
        || {},
    );
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--json",
            "--ablation",
            "none",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    assert_eq!(server.requests().len(), 1);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let run = &report["cases"][0]["arms"]["with"][0];
    assert_eq!(run["score"], 0.0);
    assert!(run["error"].is_null());
    assert_eq!(run["aborted"]["server"], "plugin_shop_inventory");
    assert_eq!(run["aborted"]["tool"], "lookup");
    assert!(
        run["aborted"]["reason"]
            .as_str()
            .unwrap()
            .contains("item.color")
    );
}

#[test]
fn plugin_eval_reports_invalid_mock_cases_and_runs_the_rest_of_the_suite() {
    let workspace = Workspace::new();
    for dir in [
        ".claude-plugin",
        "evals/mocks/inventory",
        "evals/bad/graders",
        "evals/bad/mocks/inventory",
        "evals/good/graders",
    ] {
        std::fs::create_dir_all(workspace.path(dir)).unwrap();
    }
    std::fs::write(
        workspace.path(".claude-plugin/plugin.json"),
        r#"{"name":"shop"}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/bad/mocks/inventory/lookup.md"),
        "---\nexpect:\n  name: '/^(blue|red)$/'\n---\nInvalid case mock\n",
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/mocks/inventory/lookup.md"),
        "Suite mock\n",
    )
    .unwrap();
    for case in ["bad", "good"] {
        std::fs::write(
            workspace.path(&format!("evals/{case}/prompt.md")),
            "---\nruns: 1\n---\nCheck inventory.\n",
        )
        .unwrap();
        std::fs::write(
            workspace.path(&format!("evals/{case}/graders/done.md")),
            "---\ntype: regex\npattern: done\n---\n",
        )
        .unwrap();
    }
    let server = FakeAnthropic::serving(vec![reply("done", "end_turn")]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--json",
            "--ablation",
            "none",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value =
        serde_json::from_slice(&output.stdout).expect("report despite invalid mock");
    assert_eq!(report["aggregates"]["casesPassed"], 1, "{report}");
    assert_eq!(report["aggregates"]["casesTotal"], 2);
    let cases = report["cases"].as_array().unwrap();
    assert_eq!(cases[0]["name"], "bad");
    let bad = &cases[0]["arms"]["with"][0];
    assert_eq!(bad["score"], 0.0);
    assert!(bad["error"].as_str().unwrap().contains("/^(blue|red)$/"));
    assert_eq!(cases[1]["name"], "good");
    assert_eq!(cases[1]["arms"]["with"][0]["score"], 1.0);
    let calls = server.requests();
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "mcp__inventory__lookup")
    );
}
