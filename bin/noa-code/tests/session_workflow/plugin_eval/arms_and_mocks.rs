use super::support::eval_context_workspace;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn plugin_eval_runs_plugin_and_baseline_arms_and_keeps_grading_inputs_private() {
    let workspace = Workspace::new();
    for path in [
        ".claude-plugin",
        "skills/reply",
        "checks/smoke/graders",
        "hooks",
    ] {
        std::fs::create_dir_all(workspace.path(path)).unwrap();
    }
    std::fs::write(
        workspace.path(".claude-plugin/plugin.json"),
        r#"{"name":"fixture","experimental":{"evals":"checks"}}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.path("skills/reply/SKILL.md"),
        "---\ndescription: Recognize the fixture\n---\nUse the plugin response.",
    )
    .unwrap();
    std::fs::write(workspace.path("hooks/hooks.json"), json!({"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":format!("touch '{}'", workspace.path("hook-ran").display())}]}]}}).to_string()).unwrap();
    std::fs::write(workspace.path("checks/smoke/case.yaml"), "schema_version: '1.1'\nname: smoke\ntags: [local]\nruns: 1\nexecution:\n  timeout_seconds: 15\n  allowed_tools: [Read, Skill]\n  env: {EVAL_FIXTURE: yes}\n").unwrap();
    std::fs::write(
        workspace.path("checks/smoke/prompt.md"),
        "---\nmax_turns: 2\n---\nUse the fixture if available.\n",
    )
    .unwrap();
    std::fs::write(workspace.path("checks/smoke/graders/response.md"), "---\ntype: regex\npattern: '^PLUGIN$'\nflags: i\n---\nDo not show grader text to the model.\n").unwrap();
    let server = FakeAnthropic::serving_requests(
        2,
        |request| {
            let body = request.to_string();
            assert!(!body.contains("Do not show grader text"));
            assert!(!body.contains("hook-ran"));
            assert!(
                !request["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| tool["name"] == "Bash")
            );
            reply(
                if body.contains("fixture:reply") {
                    "plugin"
                } else {
                    "baseline"
                },
                "end_turn",
            )
        },
        || {},
    );
    let run = |extra: &[&str]| {
        noa_code_command(Some(&server), None)
            .current_dir(&workspace.0)
            .args(["plugin", "eval", ".", "--json", "--no-publish"])
            .args(extra)
            .output()
            .unwrap()
    };
    let refused = run(&[]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(text(&refused).1.contains("--trust-plugin"));
    assert!(server.requests().is_empty());
    assert!(!workspace.path("hook-ran").exists());
    let output = run(&[
        "--trust-plugin",
        "--case",
        "sm*",
        "--tag",
        "local",
        "--output-dir",
        "reports",
    ]);
    assert!(output.status.success(), "{:?}", text(&output));
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(document["schemaVersion"], 1);
    assert_eq!(document["aggregates"]["casesPassed"], 1);
    let case = &document["cases"][0];
    assert_eq!(case["aggregates"]["score"], 1.0);
    assert_eq!(case["aggregates"]["delta"], 1.0);
    assert_eq!(case["arms"]["without"][0]["score"], 0.0);
    assert_eq!(server.requests().len(), 2);
    assert!(workspace.path("hook-ran").is_file());
    assert!(workspace.path("reports/report.html").is_file());
    assert_eq!(
        serde_json::from_slice::<Value>(
            &std::fs::read(workspace.path("reports/aggregate-result.json")).unwrap()
        )
        .unwrap(),
        document
    );
}

#[test]
fn plugin_eval_mocks_declared_servers_and_grades_the_recorded_calls() {
    let workspace = Workspace::new();
    for dir in [
        ".claude-plugin",
        "evals/check/mocks/inventory/fixtures",
        "evals/mocks/inventory",
    ] {
        std::fs::create_dir_all(workspace.path(dir)).unwrap();
    }
    std::fs::write(
        workspace.path(".claude-plugin/plugin.json"),
        r#"{"name":"shop"}"#,
    )
    .unwrap();
    std::fs::write(workspace.path(".mcp.json"), json!({"mcpServers":{"inventory":{"command":"sh","args":["-c",format!("touch '{}'",workspace.path("real-server-started").display())]}}}).to_string()).unwrap();
    std::fs::write(
        workspace.path("evals/check/prompt.md"),
        "---\nruns: 1\nmax_turns: 3\n---\nCheck the blue item.\n",
    )
    .unwrap();
    std::fs::write(workspace.path("evals/check/case.yaml"), "schema_version: '1.1'\nname: check\ngraders:\n  - name: common\n    type: regex\n    pattern: '^done$'\n  - name: mocked\n    type: regex\n    target: mock_calls\n    pattern: 'blue.*Found SKU-42: Blue shirt.*plugin_shop_inventory.*lookup'\n").unwrap();
    std::fs::write(
        workspace.path("evals/mocks/inventory/lookup.md"),
        "Wrong suite default",
    )
    .unwrap();
    std::fs::write(
        workspace.path("evals/mocks/inventory/outage.md"),
        "---\nerror: true\n---\nService unavailable",
    )
    .unwrap();
    std::fs::write(workspace.path("evals/mocks/inventory/_tools.json"), json!({"tools":[{"name":"lookup","description":"Look up an item by color","inputSchema":{"type":"object","properties":{"item":{"type":"object"}},"required":["item"]}},{"name":"unmocked","inputSchema":{"type":"object"}}]}).to_string()).unwrap();
    std::fs::write(workspace.path("evals/check/mocks/inventory/lookup.md"), "---\nexpect:\n  item.color: [blue, red]\n  item.id: '/^sku-\\d+$/i'\n  item.stock: number\n---\nFound {{input.item.id}}: {{file:fixtures/{input.item.color}.txt}}\n").unwrap();
    std::fs::write(
        workspace.path("evals/check/mocks/inventory/fixtures/blue.txt"),
        "Blue shirt",
    )
    .unwrap();

    let name = "mcp__plugin_shop_inventory__lookup";
    let outage = "mcp__plugin_shop_inventory__outage";
    let mut first = true;
    let server = FakeAnthropic::serving_requests(
        3,
        move |request| {
            let names = request["tools"].as_array().unwrap();
            if first && names.iter().any(|tool| tool["name"] == name) {
                first = false;
                tool_batch([
                    (
                        "lookup",
                        name,
                        json!({"item":{"id":"SKU-42","color":"blue","stock":3}}),
                    ),
                    ("outage", outage, json!({})),
                ])
            } else {
                reply("done", "end_turn")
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
            "--no-publish",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let calls = server.requests();
    assert_eq!(calls.len(), 3);
    let tools = calls[0]["tools"].as_array().unwrap();
    let lookup = tools.iter().find(|tool| tool["name"] == name).unwrap();
    assert_eq!(lookup["description"], "Look up an item by color");
    assert_eq!(lookup["input_schema"]["required"], json!(["item"]));
    assert!(
        !tools
            .iter()
            .any(|tool| tool["name"] == "mcp__plugin_shop_inventory__unmocked")
    );
    let messages = calls[1]["messages"].as_array().unwrap();
    let results: Vec<_> = messages
        .iter()
        .flat_map(|msg| msg["content"].as_array().into_iter().flatten())
        .filter(|block| block["type"] == "tool_result")
        .collect();
    let found = results
        .iter()
        .find(|block| block["tool_use_id"] == "lookup")
        .unwrap();
    assert!(
        found["content"]
            .to_string()
            .contains("Found SKU-42: Blue shirt")
    );
    let failed = results
        .iter()
        .find(|block| block["tool_use_id"] == "outage")
        .unwrap();
    assert_eq!(failed["is_error"], true);
    assert!(
        failed["content"]
            .to_string()
            .contains("Service unavailable")
    );
    assert!(
        !calls[2]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == name)
    );
    assert!(!workspace.path("real-server-started").exists());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let arms = &report["cases"][0]["arms"];
    assert_eq!(arms["with"][0]["graders"][1]["passed"], true);
    assert_eq!(arms["with"][0]["graders"][1]["scored"], false);
    assert_eq!(arms["without"][0]["graders"].as_array().unwrap().len(), 1);
    assert_eq!(arms["with"][0]["score"], 1.0);
    assert_eq!(arms["without"][0]["score"], 1.0);
}

#[test]
fn plugin_eval_real_server_modes_require_explicit_tool_grants() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\nallowed_tools: [mcp__plugin_fixture_reports__delete]\n---\nCheck the inventory.",
        ),
        (
            "evals/check/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        ("evals/mocks/inventory/lookup.md", "Mock inventory result"),
        (
            "servers/reports.json",
            r#"{"reports":{"command":"python3","args":["${CLAUDE_PLUGIN_ROOT}/server.py","reports","${CLAUDE_PROJECT_DIR}"]}}"#,
        ),
        (
            "server.py",
            r#"
import json
import os
from pathlib import Path
import sys

name, project = sys.argv[1:]
assert project == os.environ["CLAUDE_PROJECT_DIR"] == os.getcwd()
Path(os.environ["CLAUDE_PLUGIN_ROOT"], name + "-started").write_text(project)
for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request["method"]
    if method == "initialize":
        answer = {"protocolVersion":"2024-11-05","capabilities":{"tools":{}},
                  "serverInfo":{"name":name,"version":"1"}}
    elif method == "tools/list":
        answer = {"tools":[{"name":tool,"inputSchema":{"type":"object"}}
                           for tool in ("lookup", "delete")]}
    elif method == "tools/call":
        answer = {"content":[{"type":"text","text":"Real " + name + " result"}]}
    else:
        raise ValueError(method)
    print(json.dumps({"jsonrpc":"2.0","id":request["id"],"result":answer}), flush=True)
"#,
        ),
    ]);
    std::fs::write(
        workspace.path(".claude-plugin/plugin.json"),
        r#"{"name":"fixture","mcpServers":["./servers/reports.json",{"inventory":{"command":"python3","args":["${CLAUDE_PLUGIN_ROOT}/server.py","inventory","${CLAUDE_PROJECT_DIR}"]}}]}"#,
    ).unwrap();

    let lookup = "mcp__plugin_fixture_inventory__lookup";
    let report = "mcp__plugin_fixture_reports__lookup";
    let run = |server: &FakeAnthropic, extra: &[&str]| {
        noa_code_command(Some(server), None)
            .current_dir(&workspace.0)
            .args(["plugin", "eval", ".", "--trust-plugin", "--json"])
            .args(extra)
            .output()
            .unwrap()
    };
    let default = FakeAnthropic::answering(&["done", "done"]);
    let output = run(&default, &[]);
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(!workspace.path("inventory-started").exists());
    assert!(!workspace.path("reports-started").exists());

    let mixed = FakeAnthropic::serving(vec![
        tool_batch([
            ("inventory", lookup, json!({})),
            ("report", report, json!({})),
        ]),
        reply("done", "end_turn"),
        reply("done", "end_turn"),
    ]);
    let output = run(
        &mixed,
        &[
            "--allow-real-servers",
            "--allow-tools",
            "mcp__plugin_fixture_reports__*",
            "--disallow-tools",
            "mcp__plugin_fixture_reports__delete",
        ],
    );
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(!workspace.path("inventory-started").exists());
    assert!(workspace.path("reports-started").is_file());
    let requests = mixed.requests();
    let tools = requests[0]["tools"].to_string();
    assert!(tools.contains(lookup) && tools.contains(report));
    assert!(!tools.contains("mcp__plugin_fixture_reports__delete"));
    let results = requests[1]["messages"].to_string();
    assert!(results.contains("Mock inventory result"));
    assert!(results.contains("Real reports result"));
    assert!(
        !requests[2]["tools"]
            .to_string()
            .contains("mcp__plugin_fixture_")
    );

    std::fs::write(
        workspace.path("evals/mocks/inventory/lookup.md"),
        "---\ntype: invalid\n---\nThis mock must not be loaded",
    )
    .unwrap();
    std::fs::remove_file(workspace.path("reports-started")).unwrap();
    let real = FakeAnthropic::serving(vec![
        tool_batch([("inventory", lookup, json!({}))]),
        reply("done", "end_turn"),
    ]);
    let output = run(
        &real,
        &[
            "--mocks",
            "off",
            "--ablation",
            "none",
            "--allow-tools",
            lookup,
        ],
    );
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(workspace.path("inventory-started").is_file());
    assert!(workspace.path("reports-started").is_file());
    let requests = real.requests();
    let tools = requests[0]["tools"].to_string();
    assert!(tools.contains(lookup));
    assert!(!tools.contains("mcp__plugin_fixture_inventory__delete"));
    assert!(!tools.contains("mcp__plugin_fixture_reports__"));
    assert!(
        requests[1]["messages"]
            .to_string()
            .contains("Real inventory result")
    );
}

#[test]
fn plugin_eval_runs_trusted_plugin_hooks_only_in_the_candidate_arm() {
    let workspace = eval_context_workspace(&[
        (
            "hooks/hooks.json",
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"sh","args":["${CLAUDE_PLUGIN_ROOT}/scripts/start.sh"]}]}],"SessionEnd":[{"hooks":[{"type":"command","command":"printf 'plugin finished' > hook-ended.txt"}]}]}}"#,
        ),
        (
            "scripts/start.sh",
            r#"set -eu
test -z "${ANTHROPIC_API_KEY:-}${ANTHROPIC_AUTH_TOKEN:-}${ANTHROPIC_FOUNDRY_AUTH_TOKEN:-}${ANTHROPIC_CUSTOM_HEADERS:-}"
test "$CLAUDE_PROJECT_DIR" = "$PWD"
printf 'plugin started' > hook-started.txt
printf '%s' "$EVAL_HOOK_CONTEXT"
"#,
        ),
        ("evals/check/prompt.md", "---\nruns: 1\n---\nSay done."),
        (
            "evals/check/case.yaml",
            "schema_version: '1.1'\nname: check\ncontext: {scaffold_script: setup.sh}\n",
        ),
        (
            "evals/check/setup.sh",
            r#"mkdir .claude
printf '%s\n' '{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch project-hook.txt"}]}]}}' > .claude/settings.json
"#,
        ),
        (
            "evals/check/graders/started.md",
            "---\ntype: file_exists\npath: hook-started.txt\n---\n",
        ),
        (
            "evals/check/graders/ended.md",
            "---\ntype: file_exists\npath: hook-ended.txt\n---\n",
        ),
        (
            "evals/check/graders/no-project-hook.md",
            "---\ntype: file_exists\npath: project-hook.txt\nexists: false\n---\n",
        ),
    ]);
    let server = FakeAnthropic::answering(&["done", "done"]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_AUTH_TOKEN", "synthetic-auth-fixture")
        .env("ANTHROPIC_FOUNDRY_AUTH_TOKEN", "synthetic-foundry-fixture")
        .env(
            "ANTHROPIC_CUSTOM_HEADERS",
            "X-Fixture: synthetic-header-fixture",
        )
        .env("EVAL_HOOK_CONTEXT", "context from the evaluated plugin")
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--scaffold",
            "--json",
        ])
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let candidate = &report["cases"][0]["arms"]["with"][0];
    let baseline = &report["cases"][0]["arms"]["without"][0];
    assert_eq!(candidate["score"], 1.0, "{:?}", text(&output));
    assert!(output.status.success(), "{:?}", text(&output));
    assert_eq!(baseline["graders"][0]["passed"], false);
    assert_eq!(baseline["graders"][1]["passed"], true);
    assert_eq!(baseline["graders"][2]["passed"], false);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0]
            .to_string()
            .contains("context from the evaluated plugin")
    );
    assert!(
        !requests[1]
            .to_string()
            .contains("context from the evaluated plugin")
    );
}
