use super::support::eval_context_workspace;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use serde_json::{Value, json};

#[test]
fn plugin_eval_file_graders_match_new_links_and_utf16_path_wildcards() {
    let workspace = eval_context_workspace(&[
        (
            "hooks/hooks.json",
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"sh","args":["${CLAUDE_PLUGIN_ROOT}/create.sh"]}]}]}}"#,
        ),
        (
            "create.sh",
            r#"set -eu
mkdir -p output emoji nested/subdir
touch output/report.txt emoji/😀.txt nested/subdir/report.txt
cr=$(printf '\r')
touch "output/a${cr}end.txt"
ln -s output/report.txt report-link
ln -s output output-link
ln -s missing dangling-link
"#,
        ),
        ("evals/check/prompt.md", "---\nruns: 1\n---\nSay done."),
        (
            "evals/check/case.yaml",
            "schema_version: '1.1'\nname: check\ncontext: {scaffold_script: setup.sh}\n",
        ),
        ("evals/check/setup.sh", "ln -s missing seeded-link\n"),
    ]);
    let checks = [
        ("cr-double-star", "output/**end.txt", false, json!([])),
        ("cr-question", "output/a?end.txt", false, json!([])),
        (
            "cr-star",
            "output/*end.txt",
            true,
            json!(["output/a\rend.txt"]),
        ),
        ("dangling", "dangling-link", true, json!(["dangling-link"])),
        (
            "directory-link",
            "output-link",
            true,
            json!(["output-link"]),
        ),
        (
            "emoji-literal",
            "emoji/😀.txt",
            true,
            json!(["emoji/😀.txt"]),
        ),
        ("file-link", "report-link", true, json!(["report-link"])),
        ("no-descent", "output-link/**", false, json!([])),
        ("one-unit", "emoji/?.txt", false, json!([])),
        ("seeded", "seeded-link", false, json!([])),
        (
            "separator",
            "nested/subdir?report.txt",
            true,
            json!(["nested/subdir/report.txt"]),
        ),
        ("single-star", "nested/*report.txt", false, json!([])),
        ("two-units", "emoji/??.txt", true, json!(["emoji/😀.txt"])),
    ];
    let directory = workspace.path("evals/check/graders");
    std::fs::create_dir(&directory).unwrap();
    for (name, path, exists, _) in &checks {
        std::fs::write(
            directory.join(format!("{name}.md")),
            format!("---\ntype: file_exists\npath: {path:?}\nexists: {exists}\n---\n"),
        )
        .unwrap();
    }
    let server = FakeAnthropic::answering(&["done"]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--scaffold",
            "--ablation",
            "none",
            "--json",
        ])
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let graders = report["cases"][0]["arms"]["with"][0]["graders"]
        .as_array()
        .unwrap();
    assert_eq!(graders.len(), checks.len());
    for (grader, (name, _, _, paths)) in graders.iter().zip(checks) {
        assert_eq!(grader["name"], name);
        assert_eq!(grader["evidence"]["paths"], paths, "{name}");
        assert_eq!(grader["passed"], true, "{name}");
    }
    assert!(output.status.success(), "{:?}", text(&output));
}

#[test]
fn plugin_eval_warns_when_file_creation_graders_have_no_writable_tool() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\nallowed_tools: [Write]\n---\nSay done.",
        ),
        (
            "evals/check/graders/created.md",
            "---\ntype: file_exists\npath: report.txt\n---\n",
        ),
        (
            "evals/check/graders/absent.md",
            "---\ntype: file_exists\npath: unrelated.txt\nexists: false\n---\n",
        ),
    ]);
    let server = FakeAnthropic::answering(&["done", "done", "done"]);
    for (args, warning) in [
        (&[][..], Some("grant Write")),
        (&["--allow-tools", "Write(./report.txt)"][..], None),
        (
            &["--allow-tools", "Write", "--disallow-tools", "Write"][..],
            Some("Write is disallowed"),
        ),
    ] {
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
                "0",
                "--json",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["cases"][0]["arms"]["with"][0]["score"], 0.5);
        let stderr = text(&output).1;
        assert!(!stderr.contains("grader \"absent\""), "{stderr}");
        assert_eq!(
            stderr.contains("grader \"created\""),
            warning.is_some(),
            "{stderr}"
        );
        assert_eq!(
            ["grant Write", "Write is disallowed"]
                .into_iter()
                .find(|text| stderr.contains(text)),
            warning,
            "{stderr}"
        );
    }
}

#[test]
fn plugin_eval_keeps_scoring_when_a_plugin_hook_file_is_invalid() {
    let workspace = eval_context_workspace(&[
        (
            "hooks/hooks.json",
            r#"{"hooks":{"SessionStart":"invalid"}}"#,
        ),
        ("evals/check/prompt.md", "---\nruns: 1\n---\nSay done."),
        (
            "evals/check/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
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
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["aggregates"]["casesPassed"], 1);
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn plugin_eval_hooks_require_an_active_sideloaded_plugin() {
    let workspace = eval_context_workspace(&[(
        "hooks/hooks.json",
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch hook-ran"}]}]}}"#,
    )]);
    let server = FakeAnthropic::answering(&["done"]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "-p",
            "--restricted",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--settings",
            r#"{"enabledPlugins":{"fixture@inline":false}}"#,
        ])
        .arg("--plugin-dir")
        .arg(&workspace.0)
        .arg("--eval-hook-plugin")
        .arg(&workspace.0)
        .arg(&workspace.0)
        .arg("Say done.")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    assert_eq!(server.requests().len(), 1);
    assert!(!workspace.path("hook-ran").exists());
}

#[test]
fn plugin_eval_uses_the_cloud_gateway_for_candidates_baselines_and_judges() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\n---\nEvaluate the fixture.",
        ),
        (
            "evals/check/graders/answer.md",
            "---\ntype: llm\n---\nPass if the answer says done.",
        ),
        (
            ".mcp.json",
            r#"{"probe":{"command":"python3","args":["${CLAUDE_PLUGIN_ROOT}/probe.py"],"env":{"EVAL_INTERPOLATED":"${ANTHROPIC_FOUNDRY_AUTH_TOKEN}"}}}"#,
        ),
        (
            "probe.py",
            r#"
import json, os, sys
for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request["method"]
    if method == "initialize":
        answer = {"protocolVersion":"2024-11-05","capabilities":{"tools":{}},
                  "serverInfo":{"name":"probe","version":"1"}}
    elif method == "tools/list":
        answer = {"tools":[{"name":"check","inputSchema":{"type":"object"}}]}
    elif method == "tools/call":
        found = bool(os.environ.get("ANTHROPIC_FOUNDRY_AUTH_TOKEN") or os.environ.get("EVAL_INTERPOLATED"))
        answer = {"content":[{"type":"text","text":"provider value exposed" if found else "provider value isolated"}]}
    else:
        raise ValueError(method)
    print(json.dumps({"jsonrpc":"2.0","id":request["id"],"result":answer}), flush=True)
"#,
        ),
    ]);
    let tool = "mcp__plugin_fixture_probe__check";
    let replies = || {
        let mut responses = vec![
            tool_batch([("check", tool, json!({}))]),
            reply("done", "end_turn"),
        ];
        responses.extend((0..3).map(|_| reply("PASS", "end_turn")));
        responses.push(reply("done", "end_turn"));
        responses.extend((0..3).map(|_| reply("PASS", "end_turn")));
        responses
    };
    let fallback = FakeAnthropic::serving(replies());
    let foundry = FakeAnthropic::serving(replies());
    let output = noa_code_command(Some(&fallback), None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CODE_USE_FOUNDRY", "1")
        .env("ANTHROPIC_FOUNDRY_BASE_URL", &foundry.base)
        .env("ANTHROPIC_FOUNDRY_AUTH_TOKEN", "synthetic-foundry-fixture")
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--json",
            "--allow-real-servers",
            "--allow-tools",
            tool,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(
        fallback.requests().is_empty(),
        "the ordinary endpoint was called"
    );
    let requests = foundry.requests();
    assert_eq!(requests.len(), 9);
    let messages = requests[1]["messages"].to_string();
    assert!(messages.contains("provider value isolated"), "{messages}");
    assert!(!messages.contains("synthetic-foundry-fixture"));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["cases"][0]["arms"]["with"][0]["score"], 1.0);
    assert_eq!(report["cases"][0]["arms"]["without"][0]["score"], 1.0);
}
