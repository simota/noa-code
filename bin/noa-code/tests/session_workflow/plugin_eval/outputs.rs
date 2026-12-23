use super::support::eval_context_workspace;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;

#[test]
fn plugin_eval_filters_declared_case_names_with_claude_globs() {
    let workspace = eval_context_workspace(&[]);
    let names = [
        "one-a",
        "group/one-a",
        "one-[ab]",
        "日",
        "😀",
        "line\nbreak",
    ];
    for (index, name) in names.iter().enumerate() {
        let directory = workspace.path(&format!("evals/nested/case-{index}"));
        std::fs::create_dir_all(directory.join("graders")).unwrap();
        std::fs::write(
            directory.join("prompt.md"),
            format!("---\nname: {}\nruns: 1\n---\nReply done.", json!(name)),
        )
        .unwrap();
        std::fs::write(
            directory.join("graders/answer.md"),
            "---\ntype: regex\npattern: '^done$'\n---\n",
        )
        .unwrap();
    }
    for (pattern, expected) in [
        ("**/one-*", &["group/one-a"][..]),
        ("*one-a", &["one-a", "group/one-a"]),
        ("group?one-a", &["group/one-a"]),
        ("one-[ab]", &["one-[ab]"]),
        ("?", &["日"]),
        ("??", &["😀"]),
        ("line*break", &[]),
        ("line\nbreak", &["line\nbreak"]),
        ("", &names),
    ] {
        let server = FakeAnthropic::answering(&vec!["done"; names.len()]);
        let output = noa_code_command(Some(&server), None)
            .current_dir(&workspace.0)
            .args([
                "plugin",
                "eval",
                ".",
                "--trust-plugin",
                "--ablation",
                "none",
                "--json",
                "--case",
                pattern,
            ])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(i32::from(expected.is_empty())),
            "{pattern:?}: {:?}",
            text(&output)
        );
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["suite"]["caseFilter"], pattern);
        let actual: Vec<_> = report["cases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|case| case["name"].as_str().unwrap())
            .collect();
        assert_eq!(actual, expected, "{pattern:?}");
        assert_eq!(server.requests().len(), expected.len(), "{pattern:?}");
    }
}

#[test]
fn plugin_eval_runs_remaining_graders_after_regex_syntax_errors() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\n---\nReply done twice.",
        ),
        (
            "evals/check/graders/01-malformed.md",
            "---\ntype: regex\npattern: '['\nmatch: not_contains\n---\n",
        ),
        (
            "evals/check/graders/02-duplicate-flag.md",
            "---\ntype: regex\npattern: done\nflags: ii\n---\n",
        ),
        (
            "evals/check/graders/03-valid.md",
            "---\ntype: regex\npattern: done\nflags: di\nweight: 2\nmatch: 'count:2'\n---\n",
        ),
    ]);
    let server = FakeAnthropic::answering(&["Done done"]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--ablation",
            "none",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(server.requests().len(), 1);
    assert_eq!(report["aggregates"]["casesTotal"], 1);
    let case = &report["cases"][0];
    assert_eq!(case["graders"][0]["config"]["pattern"], "[");
    assert_eq!(case["graders"][1]["config"]["flags"], "ii");
    let run = &case["arms"]["with"][0];
    assert_eq!(run["error"], Value::Null);
    assert_eq!(run["score"], 0.5);
    for (index, message) in [(0, "Invalid regular expression"), (1, "Invalid flags")] {
        let grade = &run["graders"][index];
        assert_eq!(grade["passed"], false);
        assert_eq!(grade["scored"], true);
        assert!(
            grade["explanation"]
                .as_str()
                .unwrap()
                .starts_with(&format!("grader threw: {message}")),
            "{grade}"
        );
    }
    assert_eq!(run["graders"][2]["passed"], true);
    assert_eq!(run["graders"][2]["evidence"]["matches"], 2);
}

#[test]
fn plugin_eval_writes_empty_json_for_unmatched_and_unloadable_cases() {
    let workspace = eval_context_workspace(&[(
        "evals/invalid/prompt.md",
        "---\nname: broken\nruns: 1\n---\nNo grader fixture.",
    )]);
    let server = FakeAnthropic::answering(&[]);
    let run = |extra: &[&str]| {
        noa_code_command(Some(&server), None)
            .current_dir(&workspace.0)
            .args(["plugin", "eval", ".", "--trust-plugin"])
            .args(extra)
            .output()
            .unwrap()
    };
    let output = run(&["--case", "missing", "--json", "--report", "empty.html"]);
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["suite"]["caseFilter"], "missing");
    assert_eq!(report["cases"], json!([]));
    assert_eq!(report["aggregates"]["casesTotal"], 0);
    assert_eq!(report["aggregates"]["overallScore"], 0.0);
    assert!(!workspace.path("evals/results").exists());
    assert!(workspace.path("empty.html").is_file());
    let stderr = text(&output).1;
    assert!(
        stderr.contains("No eval cases found") && stderr.contains("missing"),
        "{stderr}"
    );
    assert!(!stderr.contains("requires at least one grader"), "{stderr}");

    let output = run(&[
        "--case",
        "broken",
        "--json",
        "ci.json",
        "--output-dir",
        "unused",
    ]);
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    assert_eq!(text(&output).0.trim(), "Wrote ci.json");
    let stderr = text(&output).1;
    assert!(
        stderr.contains("evals/invalid") && stderr.contains("requires at least one grader"),
        "{stderr}"
    );
    let report: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("ci.json")).unwrap()).unwrap();
    assert_eq!(report["suite"]["caseFilter"], "broken");
    assert_eq!(report["cases"], json!([]));
    assert_eq!(report["partial"], false);
    assert!(!workspace.path("unused").exists());
    assert!(server.requests().is_empty());
}

#[test]
fn plugin_eval_reports_a_missing_suite_without_creating_it() {
    let workspace = eval_context_workspace(&[]);
    let server = FakeAnthropic::answering(&[]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--json",
            "--eval-dir",
            "missing/custom",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["suite"]["plugins"], json!([]));
    assert_eq!(report["cases"], json!([]));
    assert!(text(&output).1.contains("No eval cases found"));
    assert!(!workspace.path("missing").exists());
    assert!(server.requests().is_empty());
}

#[test]
fn plugin_eval_direct_case_outside_suite_loads_plugin_and_selected_mocks() {
    let workspace = eval_context_workspace(&[
        (
            ".claude-plugin/plugin.json",
            r#"{"name":"fixture","experimental":{"evals":"quality"}}"#,
        ),
        (
            "agents/reviewer.md",
            "---\nname: reviewer\ndescription: Review the fixture\n---\nReview the item.",
        ),
        (
            "agents/selected/hidden.md",
            "---\nname: hidden\ndescription: Private grader fixture\n---\nPrivate case note.",
        ),
        (
            "agents/selected/case.yaml",
            "schema_version: '1.1'\nname: selected\nruns: 1\nexecution:\n  prompt: Evaluate one case.\n",
        ),
        (
            "agents/selected/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\nPrivate grader rubric.",
        ),
        ("agents/selected/mocks/local/lookup.md", "Case mock result"),
        ("quality/mocks/suite/lookup.md", "Suite mock result"),
        (
            "quality/invalid/prompt.md",
            "Unselected case without graders",
        ),
    ]);
    for path in ["", ".claude-plugin", ".claude-plugin/plugin.json"] {
        std::fs::set_permissions(workspace.path(path), std::fs::Permissions::from_mode(0o700))
            .unwrap();
    }
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            ("local", "mcp__local__lookup", json!({})),
            ("suite", "mcp__suite__lookup", json!({})),
        ]),
        reply("done", "end_turn"),
        reply("done", "end_turn"),
    ]);
    let run = |server: &FakeAnthropic, extra: &[&str]| {
        noa_code_command(Some(server), None)
            .current_dir(&workspace.0)
            .args([
                "plugin",
                "eval",
                "agents/selected/case.yaml",
                "--trust-plugin",
                "--json",
            ])
            .args(extra)
            .output()
            .unwrap()
    };
    let output = run(&server, &[]);
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(!text(&output).1.contains("quality/invalid"));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["cases"][0]["dir"], "agents/selected");
    assert_eq!(report["cases"][0]["aggregates"]["delta"], 0.0);
    assert!(workspace.path("quality/results").is_dir());
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        requests[0]["tools"]
            .to_string()
            .contains("fixture:reviewer")
    );
    for request in &requests {
        assert!(!request.to_string().contains("Private grader"));
        assert!(!request["tools"].to_string().contains("fixture:hidden"));
    }
    let results = requests[1]["messages"].to_string();
    assert!(
        results.contains("Case mock result") && results.contains("Suite mock result"),
        "{results}"
    );
    assert!(
        !requests[2]["tools"]
            .to_string()
            .contains("fixture:reviewer")
    );

    let server = FakeAnthropic::answering(&["done", "done"]);
    let output = run(&server, &["--eval-dir", "reports/new"]);
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(workspace.path("reports/new/results").is_dir());
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn plugin_eval_direct_case_beside_manifest_excludes_its_grading_and_fixture_files() {
    let workspace = eval_context_workspace(&[
        (
            ".claude-plugin/plugin.json",
            r#"{"name":"fixture","agents":["./agents/reviewer.md","./graders/sub/hidden.md","./fixtures/sample.md"],"experimental":{"evals":"quality"}}"#,
        ),
        (
            "agents/reviewer.md",
            "---\nname: reviewer\ndescription: Review the fixture\n---\nReview the item.",
        ),
        (
            "graders/sub/hidden.md",
            "---\nname: hidden\ndescription: Private grader fixture\n---\nPrivate case note.",
        ),
        (
            "fixtures/sample.md",
            "---\nname: sample\ndescription: Sample case input\n---\nExample input.",
        ),
        ("prompt.md", "---\nruns: 1\n---\nEvaluate the root case."),
        (
            "case.yaml",
            "schema_version: '1.1'\nname: direct\ncontext:\n  add_dirs: [fixtures]\n",
        ),
        (
            "graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\nPrivate grader rubric.",
        ),
    ]);
    for path in ["", ".claude-plugin", ".claude-plugin/plugin.json"] {
        std::fs::set_permissions(workspace.path(path), std::fs::Permissions::from_mode(0o700))
            .unwrap();
    }
    let server = FakeAnthropic::answering(&["done", "done"]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args(["plugin", "eval", "prompt.md", "--trust-plugin", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["cases"][0]["dir"], ".");
    assert_eq!(report["cases"][0]["aggregates"]["delta"], 0.0);
    assert!(workspace.path("quality/results").is_dir());
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let tools = requests[0]["tools"].to_string();
    assert!(tools.contains("fixture:reviewer"), "{tools}");
    assert!(
        !tools.contains("fixture:hidden") && !tools.contains("fixture:sample"),
        "{tools}"
    );
    assert!(!requests[0].to_string().contains("Private grader"));
}

#[test]
fn plugin_eval_direct_case_skips_a_writable_implicit_plugin() {
    let workspace = eval_context_workspace(&[
        (
            "agents/reviewer.md",
            "---\nname: reviewer\ndescription: Review the fixture\n---\nReview the item.",
        ),
        (
            "cases/selected/prompt.md",
            "---\nruns: 1\n---\nEvaluate one case.",
        ),
        (
            "cases/selected/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    std::fs::set_permissions(&workspace.0, std::fs::Permissions::from_mode(0o777)).unwrap();
    let server = FakeAnthropic::answering(&["done"]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            "cases/selected/prompt.md",
            "--trust-plugin",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["suite"]["root"],
        json!(workspace.path("cases/selected"))
    );
    assert_eq!(report["suite"]["plugins"], json!([]));
    assert!(text(&output).1.contains("writable by other users"));
    assert!(workspace.path("cases/selected/evals/results").is_dir());
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        !requests[0]["tools"]
            .to_string()
            .contains("fixture:reviewer")
    );
}

#[test]
fn plugin_eval_direct_case_refuses_a_symlinked_manifest_in_its_directory() {
    let workspace = eval_context_workspace(&[
        ("prompt.md", "---\nruns: 1\n---\nEvaluate the fixture."),
        (
            "graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    let declared = workspace.path(".claude-plugin/plugin.json");
    let actual = workspace.path(".claude-plugin/bundled.json");
    std::fs::rename(&declared, &actual).unwrap();
    std::os::unix::fs::symlink(&actual, &declared).unwrap();
    for path in ["", ".claude-plugin"] {
        std::fs::set_permissions(workspace.path(path), std::fs::Permissions::from_mode(0o700))
            .unwrap();
    }
    let server = FakeAnthropic::answering(&[]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args(["plugin", "eval", "prompt.md", "--trust-plugin", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["cases"], json!([]));
    assert!(
        text(&output)
            .1
            .contains(".claude-plugin/plugin.json is a symlink")
    );
    assert!(server.requests().is_empty());
}

#[test]
fn plugin_eval_writes_explicit_outputs_when_default_artifacts_fail() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\n---\nFinish the fixture.",
        ),
        (
            "evals/check/graders/check.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        ("blocked", "leave this file"),
    ]);
    let run = |server: &FakeAnthropic, args: &[&str]| {
        noa_code_command(Some(server), None)
            .current_dir(&workspace.0)
            .args([
                "plugin",
                "eval",
                ".",
                "--trust-plugin",
                "--ablation",
                "none",
                "--output-dir",
                "blocked",
            ])
            .args(args)
            .output()
            .unwrap()
    };
    let server = FakeAnthropic::answering(&["done"]);
    let output = run(&server, &["--json", "--report", "site/deeper/report.html"]);
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["aggregates"]["casesPassed"], 1);
    assert!(text(&output).1.contains("could not write results"));
    assert!(workspace.path("site/deeper/report.html").is_file());

    let server = FakeAnthropic::answering(&["done"]);
    let output = run(&server, &["--json", "ci/deeper/result.json"]);
    assert!(output.status.success(), "{:?}", text(&output));
    assert_eq!(text(&output).0.trim(), "Wrote ci/deeper/result.json");
    let report: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("ci/deeper/result.json")).unwrap())
            .unwrap();
    assert_eq!(report["aggregates"]["casesPassed"], 1);
    assert!(text(&output).1.contains("could not write results"));
    assert_eq!(
        std::fs::read_to_string(workspace.path("blocked")).unwrap(),
        "leave this file"
    );
}

#[test]
fn plugin_eval_reuses_artifact_paths_and_supports_a_shared_json_destination() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\n---\nFinish the fixture.",
        ),
        (
            "evals/check/graders/check.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        ("results/aggregate-result.json", "previous JSON"),
        ("results/report.html", "previous HTML"),
    ]);
    std::os::unix::fs::symlink(workspace.path("results"), workspace.path("alias")).unwrap();
    let server = FakeAnthropic::answering(&["done"]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--ablation",
            "none",
            "--output-dir",
            "results",
            "--json",
            "alias/aggregate-result.json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    assert_eq!(text(&output).0.trim(), "Wrote alias/aggregate-result.json");
    let report: Value = serde_json::from_slice(
        &std::fs::read(workspace.path("results/aggregate-result.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report["aggregates"]["casesPassed"], 1);
    assert!(
        std::fs::read_to_string(workspace.path("results/report.html"))
            .unwrap()
            .starts_with("<!doctype html>")
    );
}

#[test]
fn plugin_eval_preserves_link_targets_and_fails_only_for_required_json() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\n---\nFinish the fixture.",
        ),
        (
            "evals/check/graders/check.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        ("existing", "keep this content"),
    ]);
    std::os::unix::fs::symlink(workspace.path("existing"), workspace.path("linked.html")).unwrap();
    std::fs::hard_link(workspace.path("existing"), workspace.path("linked.json")).unwrap();
    let run = |server: &FakeAnthropic, extra: &[&str]| {
        noa_code_command(Some(server), None)
            .current_dir(&workspace.0)
            .args([
                "plugin",
                "eval",
                ".",
                "--trust-plugin",
                "--ablation",
                "none",
            ])
            .args(extra)
            .output()
            .unwrap()
    };
    let server = FakeAnthropic::answering(&["done"]);
    let output = run(&server, &["--report", "linked.html", "--json"]);
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(text(&output).1.contains("symlink"));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["aggregates"]["casesPassed"], 1);
    assert!(workspace.path("linked.html").is_symlink());

    let server = FakeAnthropic::answering(&["done"]);
    let output = run(
        &server,
        &["--json", "linked.json", "--report", "site/report.html"],
    );
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    assert!(text(&output).1.contains("hard-linked"));
    assert!(workspace.path("site/report.html").is_file());
    assert_eq!(
        std::fs::read_to_string(workspace.path("existing")).unwrap(),
        "keep this content"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("linked.json")).unwrap(),
        "keep this content"
    );
    let results = workspace.path("evals/results");
    let named: Vec<_> = std::fs::read_dir(results)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(named.len(), 2);
    for name in named {
        assert_eq!(&name[4..5], "-");
        assert_eq!(&name[10..11], "T");
        assert!(name.ends_with('Z'), "{name}");
    }
}
