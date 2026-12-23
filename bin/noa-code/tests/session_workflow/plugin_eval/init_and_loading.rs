use super::support::eval_context_workspace;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;

#[test]
fn plugin_eval_init_creates_case_files_and_rejects_unsafe_or_existing_paths() {
    let workspace = Workspace::new();
    let manifest = workspace.path(".claude-plugin/plugin.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::write(
        &manifest,
        r#"{"name":"fixture","experimental":{"evals":"checks/custom"}}"#,
    )
    .unwrap();
    let init = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .args(["plugin", "eval", "init"])
            .args(args)
            .output()
            .unwrap()
    };
    let created = init(&["--bare", "case-1"]);
    assert!(created.status.success(), "{:?}", text(&created));
    let prompt = workspace.path("checks/custom/case-1/prompt.md");
    let criteria = workspace.path("checks/custom/case-1/graders/criteria.md");
    assert!(
        std::fs::read_to_string(&prompt)
            .unwrap()
            .contains("max_turns: 10")
    );
    assert!(
        std::fs::read_to_string(&criteria)
            .unwrap()
            .contains("type: llm")
    );
    std::fs::write(&prompt, "Edited prompt").unwrap();
    assert!(!init(&["--bare", "case-1"]).status.success());
    assert_eq!(std::fs::read_to_string(&prompt).unwrap(), "Edited prompt");
    assert!(!init(&["--bare", "aux.txt"]).status.success());
    assert!(
        !init(&["--bare", "valid", "--eval-dir", "../outside"])
            .status
            .success()
    );
    let outside = Workspace::new();
    std::os::unix::fs::symlink(&outside.0, workspace.path("linked")).unwrap();
    assert!(
        !init(&["--bare", "valid", "--eval-dir", "linked/evals"])
            .status
            .success()
    );
    assert!(!outside.path("evals").exists());
    let overridden = init(&["case-2", "--eval-dir", "override"]);
    assert!(overridden.status.success(), "{:?}", text(&overridden));
    assert!(workspace.path("override/case-2/prompt.md").is_file());
}

#[test]
fn plugin_eval_uses_root_manifest_for_layout_and_loads_default_components() {
    let workspace = Workspace::new();
    for (relative, body) in [
        (
            "plugin.json",
            r#"{"name":"ignored","agents":"./extras/other.md","experimental":{"evals":"checks"}}"#,
        ),
        (
            "agents/reviewer.md",
            "---\nname: reviewer\ndescription: Review the fixture\n---\nReview instructions.",
        ),
        (
            "extras/other.md",
            "---\nname: other\ndescription: Read the extra fixture\n---\nExtra instructions.",
        ),
        (
            "checks/probe/prompt.md",
            "---\nruns: 1\n---\nEvaluate the fixture.",
        ),
        (
            "checks/probe/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ] {
        let path = workspace.path(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let name = workspace.0.file_name().unwrap().to_str().unwrap();
    let agent = format!("{name}:reviewer");
    let run = |server: &FakeAnthropic, target: &str| {
        noa_code_command(Some(server), None)
            .current_dir(&workspace.0)
            .args(["plugin", "eval", target, "--trust-plugin", "--json"])
            .output()
            .unwrap()
    };
    let server = FakeAnthropic::answering(&["done", "done"]);
    let output = run(&server, ".");
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["suite"]["plugins"],
        json!([{"name": name, "path": workspace.0}])
    );
    assert_eq!(report["cases"][0]["name"], "probe");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let candidate = requests[0]["tools"].to_string();
    assert!(candidate.contains(&agent), "{candidate}");
    assert!(!candidate.contains(":other") && !candidate.contains("ignored:"));
    assert!(!requests[1]["tools"].to_string().contains(&agent));

    std::fs::set_permissions(&workspace.0, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(
        workspace.path("plugin.json"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let server = FakeAnthropic::answering(&["done", "done"]);
    let output = run(&server, "checks/probe/prompt.md");
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["suite"]["root"], json!(workspace.0));
    assert_eq!(report["suite"]["plugins"][0]["name"], name);
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn plugin_eval_init_prefers_nested_manifest_and_explicit_directory() {
    let workspace = Workspace::new();
    let init = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .args(["plugin", "eval", "init", "--bare"])
            .args(args)
            .output()
            .unwrap()
    };
    std::fs::write(
        workspace.path("plugin.json"),
        r#"{"experimental":{"evals":"checks/direct"}}"#,
    )
    .unwrap();
    let output = init(&["first"]);
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(workspace.path("checks/direct/first/prompt.md").is_file());

    std::fs::create_dir(workspace.path(".claude-plugin")).unwrap();
    std::fs::write(
        workspace.path(".claude-plugin/plugin.json"),
        r#"{"name":"fixture","experimental":{"evals":["./checks/nested","unused"]}}"#,
    )
    .unwrap();
    let output = init(&["second"]);
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(workspace.path("checks/nested/second/prompt.md").is_file());
    assert!(!workspace.path("checks/direct/second").exists());

    let output = init(&["third", "--eval-dir", "override"]);
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(workspace.path("override/third/prompt.md").is_file());
    assert!(!workspace.path("checks/nested/third").exists());
}

#[test]
fn plugin_eval_warns_and_falls_back_for_invalid_manifest_directories() {
    let workspace = eval_context_workspace(&[
        (
            ".claude-plugin/plugin.json",
            r#"{"name":"fixture","experimental":{"evals":"../outside"}}"#,
        ),
        (
            "plugin.json",
            r#"{"experimental":{"evals":"should-not-be-used"}}"#,
        ),
        ("evals/probe/prompt.md", "---\nruns: 1\n---\nSay done."),
        (
            "evals/probe/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    let server = FakeAnthropic::answering(&["done", "done"]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args(["plugin", "eval", ".", "--trust-plugin", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let stderr = text(&output).1;
    assert!(
        stderr.contains("Warning: ignoring experimental.evals") && stderr.contains("using evals/"),
        "{stderr}"
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["cases"][0]["name"], "probe");
    assert_eq!(server.requests().len(), 2);

    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            "init",
            "--bare",
            "other",
            "--eval-dir",
            "../outside",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(text(&output).1.contains("--eval-dir must stay inside"));
    assert!(!workspace.path("evals/other").exists());
}

#[test]
fn plugin_eval_keeps_successful_cases_when_case_files_fail_to_load() {
    let workspace = eval_context_workspace(&[
        (
            "evals/01-bad/prompt.md",
            "---\nname: broken\nruns: wrong\ntags: [broken]\n---\nInvalid fixture.",
        ),
        (
            "evals/01-bad/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        (
            "evals/02-first/prompt.md",
            "---\nname: shared\nruns: 1\ntags: [passing]\n---\nFirst fixture.",
        ),
        (
            "evals/02-first/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        (
            "evals/03-second/prompt.md",
            "---\nname: shared\nruns: 1\ntags: [passing]\n---\nSecond fixture.",
        ),
        (
            "evals/03-second/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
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
                "--json",
            ])
            .args(extra)
            .output()
            .unwrap()
    };
    let server = FakeAnthropic::answering(&["done", "done"]);
    let output = run(&server, &["--output-dir", "mixed"]);
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let stderr = text(&output).1;
    assert!(
        stderr.contains("evals/01-bad") && stderr.contains("runs must be an integer"),
        "{stderr}"
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["partial"], false);
    assert_eq!(report["aggregates"]["casesTotal"], 2);
    assert_eq!(report["aggregates"]["casesPassed"], 2);
    assert_eq!(report["cases"][0]["name"], "shared");
    assert_eq!(report["cases"][1]["name"], "shared");
    assert_eq!(report["cases"][0]["dir"], "evals/02-first");
    assert_eq!(report["cases"][1]["dir"], "evals/03-second");
    assert_eq!(server.requests().len(), 2);
    assert!(workspace.path("mixed/report.html").is_file());
    let persisted: Value = serde_json::from_slice(
        &std::fs::read(workspace.path("mixed/aggregate-result.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(persisted, report);

    let server = FakeAnthropic::answering(&["done", "done"]);
    let output = run(&server, &["--case", "sha*", "--tag", "passing", "other"]);
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(!text(&output).1.contains("01-bad"));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["suite"]["caseFilter"], "sha*");
    assert_eq!(report["suite"]["tagFilters"], json!(["passing", "other"]));
    assert_eq!(report["aggregates"]["casesPassed"], 2);
    assert_eq!(server.requests().len(), 2);

    let server = FakeAnthropic::answering(&["done", "done"]);
    let output = run(&server, &["--tag", "passing"]);
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(!text(&output).1.contains("01-bad"));
    assert_eq!(server.requests().len(), 2);
}
