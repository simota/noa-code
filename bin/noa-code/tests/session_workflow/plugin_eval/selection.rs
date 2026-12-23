use super::support::eval_context_workspace;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn plugin_eval_preapproves_agent_and_task_tools_without_allowing_shell_or_write() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\nallowed_tools: [Agent, TaskCreate, TaskUpdate, TaskGet, TaskList, TodoWrite, Bash, Write]\n---\nTrack and review a task.",
        ),
        (
            "evals/check/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "create",
            "TaskCreate",
            json!({"subject":"Check fixture","description":"Review the local fixture"}),
        )]),
        tool_batch([(
            "update",
            "TaskUpdate",
            json!({"taskId":"1","status":"completed"}),
        )]),
        tool_batch([
            ("get", "TaskGet", json!({"taskId":"1"})),
            ("list", "TaskList", json!({})),
        ]),
        tool_batch([(
            "todo",
            "TodoWrite",
            json!({"todos":[{"content":"Review fixture","status":"completed","activeForm":"Reviewing fixture"}]}),
        )]),
        tool_batch([(
            "delegate",
            "Agent",
            json!({"description":"Check fixture","prompt":"Review the fixture","subagent_type":"Explore"}),
        )]),
        reply("Exploration found the fixture.", "end_turn"),
        reply("done", "end_turn"),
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
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = server.requests();
    let names = |request: &Value| -> Vec<String> {
        request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_ascii_lowercase())
            .collect()
    };
    let offered = names(&requests[0]);
    for name in [
        "agent",
        "taskcreate",
        "taskupdate",
        "taskget",
        "tasklist",
        "taskstop",
        "todowrite",
    ] {
        assert!(offered.iter().any(|tool| tool == name), "{offered:?}");
    }
    assert!(!offered.iter().any(|name| name == "bash" || name == "write"));
    assert_eq!(requests.len(), 7);
    let results = requests[4]["messages"].to_string();
    assert!(
        results.contains("Review the local fixture") && results.contains("completed"),
        "{results}"
    );
    assert!(
        requests[5]["messages"]
            .to_string()
            .contains("Review the fixture")
    );
    assert!(
        !names(&requests[5])
            .iter()
            .any(|name| name == "bash" || name == "write")
    );
    let final_history = requests[6]["messages"].to_string();
    assert!(final_history.contains("Checklist updated."));
    assert!(final_history.contains("Exploration found the fixture."));
}

#[test]
fn plugin_eval_selects_plugins_and_mcp_servers_per_case() {
    let workspace = eval_context_workspace(&[
        (
            "agents/default.md",
            "---\nname: default\ndescription: Default suite agent\n---\nDefault instructions.",
        ),
        ("second/.claude-plugin/plugin.json", r#"{"name":"second"}"#),
        (
            "second/agents/reader.md",
            "---\nname: reader\ndescription: Read the second fixture\n---\nSecond instructions.",
        ),
        (
            "evals/01-selected/third/.claude-plugin/plugin.json",
            r#"{"name":"third"}"#,
        ),
        (
            "evals/01-selected/third/agents/reader.md",
            "---\nname: reader\ndescription: Read the third fixture\n---\nThird instructions.",
        ),
        (
            "evals/01-selected/prompt.md",
            "---\nruns: 1\nplugins: ['../../second', './third', '../../second']\n---\nRun the selected plugins.",
        ),
        (
            "evals/01-selected/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        (
            "evals/01-selected/mocks/inventory/lookup.md",
            "Mock inventory result",
        ),
        (
            "evals/02-default/prompt.md",
            "---\nruns: 1\nplugins: []\n---\nRun the enclosing plugin.",
        ),
        (
            "evals/02-default/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    for relative in ["second", "evals/01-selected/third"] {
        std::fs::write(
            workspace.path(&format!("{relative}/server.sh")),
            MCP_STDIO_FIXTURE,
        )
        .unwrap();
        let config = json!({"mcpServers":{
            "inventory":{"command":"sh","args":["-c", ": > \"$CLAUDE_PLUGIN_ROOT/inventory-started\""]},
            "reports":{"command":"sh","args":["${CLAUDE_PLUGIN_ROOT}/server.sh"]},
        }});
        std::fs::write(
            workspace.path(&format!("{relative}/.mcp.json")),
            config.to_string(),
        )
        .unwrap();
    }
    let names = [
        "mcp__plugin_second_inventory__lookup",
        "mcp__plugin_third_inventory__lookup",
        "mcp__plugin_second_reports__lookup",
        "mcp__plugin_third_reports__lookup",
    ];
    let server = FakeAnthropic::serving(
        std::iter::once(tool_batch(
            ["second_mock", "third_mock", "second_real", "third_real"]
                .into_iter()
                .zip(names)
                .map(|(id, name)| (id, name, json!({}))),
        ))
        .chain((0..4).map(|_| reply("done", "end_turn")))
        .collect(),
    );
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--json",
            "--allow-real-servers",
            "--allow-tools",
            names[2],
            names[3],
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["suite"]["plugins"],
        json!([
            {"name":"second","path":workspace.path("second")},
            {"name":"third","path":workspace.path("evals/01-selected/third")},
            {"name":"fixture","path":workspace.0},
        ])
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    let selected = requests[0]["tools"].to_string();
    assert!(selected.contains("second:reader") && selected.contains("third:reader"));
    assert!(!selected.contains("fixture:default"));
    assert!(
        names.iter().all(|name| selected.contains(name)),
        "{selected}"
    );
    let results = requests[1]["messages"].to_string();
    assert_eq!(results.matches("Mock inventory result").count(), 2);
    assert_eq!(results.matches("fixture lookup result").count(), 2);
    let baseline = requests[2]["tools"].to_string();
    assert!(!baseline.contains("second:reader") && !baseline.contains("third:reader"));
    assert!(names.iter().all(|name| !baseline.contains(name)));
    assert!(requests[3]["tools"].to_string().contains("fixture:default"));
    assert!(!requests[4]["tools"].to_string().contains("fixture:default"));
    assert!(!workspace.path("second/inventory-started").exists());
    assert!(
        !workspace
            .path("evals/01-selected/third/inventory-started")
            .exists()
    );
}

#[test]
fn plugin_eval_rejects_plugin_paths_outside_the_target_and_in_graders() {
    let outside = eval_context_workspace(&[]);
    let workspace = eval_context_workspace(&[
        (
            "evals/01-link/prompt.md",
            "---\nruns: 1\nplugins: ['../../symlink']\n---\nOutside plugin.",
        ),
        (
            "evals/01-link/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        (
            "evals/02-graders/prompt.md",
            "---\nruns: 1\nplugins: ['./graders/plugin']\n---\nHidden grader plugin.",
        ),
        (
            "evals/02-graders/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        (
            "evals/02-graders/graders/plugin/.claude-plugin/plugin.json",
            r#"{"name":"hidden"}"#,
        ),
        (
            "evals/03-missing/prompt.md",
            "---\nruns: 1\nplugins: ['./missing']\n---\nMissing plugin.",
        ),
        (
            "evals/03-missing/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        (
            "evals/04-good/prompt.md",
            "---\nruns: 1\nplugins: ['../..']\n---\nA normal case.",
        ),
        (
            "evals/04-good/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    std::os::unix::fs::symlink(&outside.0, workspace.path("symlink")).unwrap();
    let server = FakeAnthropic::answering(&["done"]);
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
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let stderr = text(&output).1;
    assert!(
        stderr.contains("outside the eval target") && stderr.contains("./missing"),
        "{stderr}"
    );
    assert_eq!(report["aggregates"]["casesTotal"], 2);
    assert_eq!(report["cases"][0]["name"], "02-graders");
    let error = report["cases"][0]["arms"]["with"][0]["error"]
        .as_str()
        .unwrap();
    assert!(error.contains("case files, graders, or mocks"), "{error}");
    assert_eq!(report["cases"][1]["name"], "04-good");
    assert_eq!(report["cases"][1]["aggregates"]["score"], 1.0);
    assert_eq!(server.requests().len(), 1);

    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--json",
            "--case",
            "03-missing",
            "--output-dir",
            "missing-report",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["cases"], json!([]));
    assert_eq!(report["aggregates"]["overallScore"], 0.0);
}

#[test]
fn plugin_eval_supports_standalone_cases_and_only_compares_resolved_plugins() {
    let workspace = Workspace::new();
    for (name, body) in [
        (
            "evals/01-plugin/prompt.md",
            "---\nruns: 1\nplugins: ['./fixture']\n---\nEvaluate the local fixture.",
        ),
        (
            "evals/01-plugin/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        (
            "evals/01-plugin/fixture/.claude-plugin/plugin.json",
            r#"{"name":"nested"}"#,
        ),
        (
            "evals/01-plugin/fixture/agents/reviewer.md",
            "---\nname: reviewer\ndescription: Review the fixture\n---\nReview instructions.",
        ),
        (
            "evals/02-plain/prompt.md",
            "---\nruns: 1\n---\nEvaluate without a plugin.",
        ),
        (
            "evals/02-plain/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ] {
        let path = workspace.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let run = |server: &FakeAnthropic, target: &str, extra: &[&str]| {
        noa_code_command(Some(server), None)
            .current_dir(&workspace.0)
            .args(["plugin", "eval", target, "--trust-plugin", "--json"])
            .args(extra)
            .output()
            .unwrap()
    };
    let server = FakeAnthropic::answering(&["done", "done", "done"]);
    let output = run(&server, ".", &[]);
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["cases"][0]["aggregates"]["delta"], 0.0);
    assert!(report["cases"][1]["arms"].get("without").is_none());
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[0]["tools"].to_string().contains("nested:reviewer"));
    assert!(!requests[1]["tools"].to_string().contains("nested:reviewer"));
    assert!(!requests[2]["tools"].to_string().contains("nested:reviewer"));

    let server = FakeAnthropic::answering(&["done", "done"]);
    let output = run(&server, "evals/01-plugin/prompt.md", &[]);
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["suite"]["root"],
        json!(workspace.path("evals/01-plugin"))
    );
    assert_eq!(report["cases"][0]["aggregates"]["delta"], 0.0);
    assert_eq!(server.requests().len(), 2);

    let server = FakeAnthropic::answering(&[]);
    let output = run(
        &server,
        "evals/02-plain/prompt.md",
        &["--ablation", "with-without"],
    );
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["cases"][0]["arms"]["with"][0]["error"],
        "Ablation requested but no plugin resolved"
    );
    assert!(server.requests().is_empty());
}
