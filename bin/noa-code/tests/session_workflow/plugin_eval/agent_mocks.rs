use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::reply_with_usage;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn plugin_eval_agent_mock_shares_history_and_replays_recorded_answers() {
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
        r#"{"name":"shop"}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/check/prompt.md"),
        "---\nruns: 1\nmax_turns: 4\n---\nCheck the inventory.",
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/check/graders/done.md"),
        "---\ntype: regex\npattern: '^done$'\n---\n",
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/mocks/inventory/_server.md"),
        "---\ntype: agent\ntools: [reserve, status, info]\n---\nSimulate the blue-shirt stockroom.",
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/mocks/inventory/info.md"),
        "Static tool override",
    )
    .unwrap();
    let reserve = || tool_batch([("reserve", "mcp__inventory__reserve", json!({"sku":"blue"}))]);
    let status = || {
        tool_batch([
            ("status", "mcp__inventory__status", json!({"sku":"blue"})),
            ("info", "mcp__inventory__info", json!({})),
        ])
    };
    let run = |server: &FakeAnthropic, output: &str| {
        noa_code_command(Some(server), None)
            .current_dir(&workspace.0)
            .args([
                "plugin",
                "eval",
                ".",
                "--trust-plugin",
                "--json",
                "--ablation",
                "none",
                "--judge-model",
                "haiku",
                "--mocks",
                "record",
                "--output-dir",
                output,
            ])
            .output()
            .unwrap()
    };
    let replies = || {
        vec![
            reserve(),
            reply(r#"{"output":"reserved-one","error":false}"#, "end_turn"),
            status(),
            reply(
                r#"{"output":"one still reserved","error":false}"#,
                "end_turn",
            ),
            reply("done", "end_turn"),
        ]
    };
    let earlier = FakeAnthropic::serving(replies());
    assert!(run(&earlier, "first").status.success());
    let server = FakeAnthropic::serving(replies());
    let output = run(&server, "first");
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(
        !text(&output).1.contains("could not write results"),
        "{:?}",
        text(&output)
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    assert_ne!(requests[0]["model"], requests[1]["model"]);
    assert!(
        requests[1]["messages"]
            .to_string()
            .contains("Simulate the blue-shirt stockroom.")
    );
    assert!(requests[1]["tools"].as_array().is_none_or(Vec::is_empty));
    assert!(requests[3]["messages"].to_string().contains("reserved-one"));
    assert!(
        requests[4]["messages"]
            .to_string()
            .contains("one still reserved")
    );
    assert!(
        requests[4]["messages"]
            .to_string()
            .contains("Static tool override")
    );

    let recordings = workspace.path("first/mock-recordings");
    let instructions = std::fs::read_to_string(recordings.join("ADOPT.txt")).unwrap();
    assert!(instructions.contains("evals/mocks/.replay/inventory"));
    let mut files = Vec::new();
    let mut queue = vec![recordings];
    while let Some(dir) = queue.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                queue.push(entry.path());
            } else if entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                files.push(entry.path());
            }
        }
    }
    assert_eq!(files.len(), 2);
    let replay = workspace.path("evals/mocks/.replay/inventory");
    std::fs::create_dir_all(&replay).unwrap();
    for path in files {
        std::fs::copy(&path, replay.join(path.file_name().unwrap())).unwrap();
    }
    let cached = FakeAnthropic::serving(vec![reserve(), status(), reply("done", "end_turn")]);
    let output = run(&cached, "replayed");
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = cached.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[1]["messages"].to_string().contains("reserved-one"));
    assert!(
        requests[2]["messages"]
            .to_string()
            .contains("one still reserved")
    );
    assert!(!workspace.path("replayed/mock-recordings").exists());
}

#[test]
fn plugin_eval_agent_mock_aborts_and_does_not_export_failed_runs() {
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
        r#"{"name":"shop"}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/check/prompt.md"),
        "---\nruns: 1\nmax_turns: 4\n---\nCheck the inventory.",
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/check/graders/done.md"),
        "---\ntype: regex\npattern: done\n---\n",
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/mocks/inventory/lookup.md"),
        "---\ntype: agent\nabort_when: An unknown item is requested\n---\nSimulate the stockroom.",
    )
    .unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("found", "mcp__inventory__lookup", json!({"sku":"blue"}))]),
        reply(r#"{"output":"Blue shirt"}"#, "end_turn"),
        tool_batch([("lookup", "mcp__inventory__lookup", json!({"sku":"unknown"}))]),
        reply(r#"{"abort":"Unknown item"}"#, "end_turn"),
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
            "--output-dir",
            "report",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let arm = &report["cases"][0]["arms"]["with"][0];
    assert_eq!(arm["score"], 0.0);
    assert_eq!(
        arm["aborted"],
        json!({"server":"inventory","tool":"lookup","reason":"Unknown item"})
    );
    assert!(arm["error"].is_null());
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    assert!(
        requests[1]["messages"]
            .to_string()
            .contains("An unknown item is requested")
    );
    assert!(!workspace.path("report/mock-recordings").exists());
}

#[test]
fn plugin_eval_prefers_installed_ids_and_keeps_named_reports_in_the_working_directory() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let config = workspace.path("config");
    let market = workspace.path("market");
    let installed = market.join("package");
    let shadow = project.join("entry");
    let catalog = market.join(".claude-plugin/marketplace.json");
    let files = [
        (
            catalog.clone(),
            r#"{"name":"catalog","owner":{"name":"Fixture"},"plugins":[{"name":"entry","source":"./package"}]}"#,
        ),
        (
            installed.join(".claude-plugin/plugin.json"),
            r#"{"name":"installed-tool","experimental":{"evals":"quality"}}"#,
        ),
        (
            installed.join("quality/current/prompt.md"),
            "---\nruns: 1\n---\nEvaluate the live source.",
        ),
        (
            installed.join("quality/current/graders/answer.md"),
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        (
            shadow.join(".claude-plugin/plugin.json"),
            r#"{"name":"folder-tool"}"#,
        ),
        (
            shadow.join("evals/shadow/prompt.md"),
            "---\nruns: 1\n---\nEvaluate the folder.",
        ),
        (
            shadow.join("evals/shadow/graders/answer.md"),
            "---\ntype: regex\npattern: '^folder$'\n---\n",
        ),
    ];
    std::fs::create_dir(&config).unwrap();
    for (path, contents) in files {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
    let invoke = |server: Option<&FakeAnthropic>, args: &[&str]| {
        noa_code_command(server, None)
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", config.join("plugins"))
            .args(args)
            .output()
            .unwrap()
    };
    for args in [
        &["plugin", "marketplace", "add", market.to_str().unwrap()][..],
        &["plugin", "install", "entry@catalog"][..],
    ] {
        let output = invoke(None, args);
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
    }
    let server = FakeAnthropic::answering(&["done"]);
    let output = invoke(
        Some(&server),
        &["plugin", "eval", "entry", "--json", "--ablation", "none"],
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["suite"]["pluginId"], "entry@catalog");
    assert_eq!(report["suite"]["root"], json!(installed));
    assert_eq!(
        report["suite"]["plugins"],
        json!([{"name":"installed-tool","path":installed}])
    );
    assert_eq!(report["cases"][0]["name"], "current");
    assert!(project.join("evals/results").is_dir());
    assert!(!installed.join("quality/results").exists());
    assert!(!project.join("quality/results").exists());
    assert_eq!(server.requests().len(), 1);
    assert!(
        server.requests()[0]
            .to_string()
            .contains("Evaluate the live source.")
    );

    let empty = invoke(
        None,
        &[
            "plugin",
            "eval",
            "entry@catalog",
            "--case",
            "absent",
            "--json",
        ],
    );
    assert_eq!(empty.status.code(), Some(1), "{:?}", text(&empty));
    let report: Value = serde_json::from_slice(&empty.stdout).unwrap();
    assert_eq!(report["suite"]["pluginId"], "entry@catalog");
    assert_eq!(report["cases"], json!([]));

    std::fs::rename(&catalog, catalog.with_extension("saved")).unwrap();
    let broken = invoke(
        None,
        &["plugin", "eval", "entry", "--json", "--trust-plugin"],
    );
    assert_eq!(broken.status.code(), Some(1), "{:?}", text(&broken));
    assert!(broken.stdout.is_empty(), "{:?}", text(&broken));
    let stderr = text(&broken).1;
    assert!(
        stderr.contains("entry")
            && stderr.contains("where sessions load")
            && stderr.contains("local marketplace manifest"),
        "{stderr}"
    );

    let server = FakeAnthropic::answering(&["folder"]);
    let explicit = invoke(
        Some(&server),
        &[
            "plugin",
            "eval",
            "./entry",
            "--trust-plugin",
            "--json",
            "--ablation",
            "none",
        ],
    );
    assert!(explicit.status.success(), "{:?}", text(&explicit));
    let report: Value = serde_json::from_slice(&explicit.stdout).unwrap();
    assert_eq!(report["suite"]["root"], json!(shadow));
    assert!(report["suite"].get("pluginId").is_none());
    assert_eq!(report["cases"][0]["name"], "shadow");
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn plugin_eval_resolves_personal_plugins_and_uses_majority_judge_votes() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let plugin = config.path("skills/fixture");
    for directory in [".claude-plugin", "evals/judge/graders", "skills/overview"] {
        std::fs::create_dir_all(plugin.join(directory)).unwrap();
    }
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"fixture"}"#,
    )
    .unwrap();
    std::fs::write(
        plugin.join("skills/overview/SKILL.md"),
        "---\ndescription: Explain the fixture\n---\nProduce one clear explanation.\n",
    )
    .unwrap();
    std::fs::write(
        plugin.join("evals/judge/prompt.md"),
        "---\nruns: 1\n---\nExplain the fixture.\n",
    )
    .unwrap();
    std::fs::write(
        plugin.join("evals/judge/graders/answer.md"),
        "---\ntype: llm\nweight: 1\n---\nThe answer contains a clear explanation.\n",
    )
    .unwrap();
    let server = FakeAnthropic::answering(&[
        "The fixture demonstrates an evaluation.",
        "PASS",
        "FAIL",
        "PASS",
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config.0)
        .args([
            "plugin",
            "eval",
            "fixture@skills-dir",
            "--ablation",
            "none",
            "--json",
            "--judge-model",
            "haiku",
            "--no-publish",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(document["suite"]["pluginId"], "fixture@skills-dir");
    let case = &document["cases"][0];
    assert_eq!(case["graders"][0]["type"], "llm");
    assert_eq!(
        case["graders"][0]["graderMarkdown"],
        "The answer contains a clear explanation."
    );
    assert_eq!(
        case["arms"]["with"][0]["graders"][0]["evidence"]["votes"],
        json!(["PASS", "FAIL", "PASS"])
    );
    assert_eq!(
        document["cases"][0]["arms"]["with"][0]["graders"][0]["passed"],
        true
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    assert!(requests[0].to_string().contains("fixture:overview"));
    for judge in &requests[1..] {
        assert!(
            judge
                .to_string()
                .contains("The answer contains a clear explanation")
        );
        assert!(
            judge
                .to_string()
                .contains("The fixture demonstrates an evaluation")
        );
        assert!(judge["tools"].as_array().is_none_or(Vec::is_empty));
    }
    assert!(workspace.path("evals/results").is_dir());
    assert!(!plugin.join("evals/results").exists());
}

#[test]
fn plugin_eval_single_case_grades_files_written_only_inside_its_workspace() {
    let workspace = Workspace::new();
    for directory in [".claude-plugin", "evals/write/graders", "evals/ignored"] {
        std::fs::create_dir_all(workspace.path(directory)).unwrap();
    }
    std::fs::write(
        workspace.path(".claude-plugin/plugin.json"),
        r#"{"name":"fixture"}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/write/prompt.md"),
        "---\nruns: 1\n---\nCreate a result file.\n",
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/write/graders/file.md"),
        "---\ntype: file_exists\npath: result.txt\n---\n",
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/ignored/prompt.md"),
        "This case is outside the selection.",
    )
    .unwrap();
    let outside = workspace.path("outside.txt");
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            (
                "inside_file",
                "write",
                json!({"path":"result.txt","content":"fixture output"}),
            ),
            (
                "outside_file",
                "write",
                json!({"path":outside,"content":"fixture outside"}),
            ),
        ]),
        reply("Done", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            "evals/write/prompt.md",
            "--trust-plugin",
            "--ablation",
            "none",
            "--allow-tools",
            "Write",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(document["aggregates"]["casesTotal"], 1);
    assert_eq!(
        document["cases"][0]["arms"]["with"][0]["graders"][0]["passed"],
        true
    );
    assert!(!outside.exists());
    assert!(!workspace.path("result.txt").exists());
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let tool_results = requests[1]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_array()
        .unwrap();
    assert!(
        tool_results
            .iter()
            .any(|result| result["tool_use_id"] == "outside_file" && result["is_error"] == true)
    );
}

#[test]
fn plugin_eval_cost_ceiling_stops_agent_mock_answers() {
    let workspace = Workspace::new();
    for (path, contents) in [
        (".claude-plugin/plugin.json", r#"{"name":"shop"}"#),
        (
            "evals/check/prompt.md",
            "---\nruns: 1\nmax_turns: 4\n---\nCheck the inventory.",
        ),
        (
            "evals/check/graders/done.md",
            "---\ntype: regex\npattern: done\n---\n",
        ),
        (
            "evals/mocks/inventory/lookup.md",
            "---\ntype: agent\n---\nSimulate the stockroom.",
        ),
    ] {
        let path = workspace.path(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
    let server = FakeAnthropic::serving(vec![
        tool_batch([("one", "mcp__inventory__lookup", json!({"sku":"blue"}))]),
        reply_with_usage(
            r#"{"output":"Blue shirt"}"#,
            "end_turn",
            json!({"input_tokens": 2000, "output_tokens": 100}),
        ),
        tool_batch([("two", "mcp__inventory__lookup", json!({"sku":"red"}))]),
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
    assert_eq!(
        run["error"],
        "Cost ceiling reached before answering an agent mock"
    );
    assert_eq!(run["score"], 0.0);
    assert_eq!(server.requests().len(), 3);
}
