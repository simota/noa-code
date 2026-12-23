use super::support::eval_context_workspace;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use serde_json::{Value, json};
use std::path::Path;

#[test]
fn plugin_eval_reads_supporting_files_from_the_staged_skill() {
    let workspace = eval_context_workspace(&[
        (
            "skills/lookup/SKILL.md",
            "---\ndescription: Look up the fixture\n---\nRead asset-start:${CLAUDE_SKILL_DIR}/references/table.json:asset-end\n",
        ),
        (
            "skills/lookup/references/table.json",
            r#"{"label":"bundled fixture value"}"#,
        ),
        (
            "skills/lookup/references/local.txt",
            "Read the documentation.",
        ),
        (
            "evals/check/prompt.md",
            "---\nruns: 1\n---\nLook up the fixture.",
        ),
        (
            "evals/check/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    std::os::unix::fs::symlink(
        workspace.path("evals/check/graders/answer.md"),
        workspace.path("skills/lookup/references/omitted.txt"),
    )
    .unwrap();
    let original_asset = workspace.path("skills/lookup/references/table.json");
    let original_path = original_asset.clone();
    let mut turn = 0;
    let server = FakeAnthropic::serving_requests(
        3,
        move |request| {
            turn += 1;
            match turn {
                1 => tool_batch([("skill", "Skill", json!({"skill":"fixture:lookup"}))]),
                2 => {
                    let messages = request["messages"].to_string();
                    let (_, asset) = messages.split_once("asset-start:").unwrap();
                    let (asset, _) = asset.split_once(":asset-end").unwrap();
                    let related = Path::new(asset).with_file_name("omitted.txt");
                    tool_batch([
                        ("read-staged", "read", json!({"path":asset})),
                        ("read-unstaged", "read", json!({"path":original_path})),
                        ("read-omitted", "read", json!({"path":related})),
                        (
                            "edit-staged",
                            "write",
                            json!({"path":asset,"content":"replacement"}),
                        ),
                    ])
                }
                _ => reply("done", "end_turn"),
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
            "--ablation",
            "none",
            "--trust-plugin",
            "--json",
            "--allow-tools",
            "Write",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let results = requests[2]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_array()
        .unwrap();
    let staged = results
        .iter()
        .find(|row| row["tool_use_id"] == "read-staged")
        .unwrap();
    assert!(
        staged["content"]
            .to_string()
            .contains("bundled fixture value"),
        "{staged}"
    );
    for id in ["read-unstaged", "read-omitted", "edit-staged"] {
        let denied = results.iter().find(|row| row["tool_use_id"] == id).unwrap();
        assert_eq!(denied["is_error"], true, "{denied}");
    }
    assert_eq!(
        std::fs::read_to_string(original_asset).unwrap(),
        r#"{"label":"bundled fixture value"}"#
    );
}

#[test]
fn plugin_eval_reads_root_skill_assets_and_keeps_both_eval_suites_hidden() {
    let workspace = eval_context_workspace(&[
        (
            "plugin.json",
            r#"{"name":"root-fixture","experimental":{"evals":"quality/suite"}}"#,
        ),
        (
            "SKILL.md",
            "---\ndescription: Read the root skill data\n---\nRead asset-start:${CLAUDE_SKILL_DIR}/references/reference.tsv:asset-end from root-start:${CLAUDE_PLUGIN_ROOT}:root-end\n",
        ),
        ("references/reference.tsv", "model\troot-skill-table\n"),
        ("settings.json", r#"{"fixture":"project configuration"}"#),
        (
            "quality/suite/private/prompt.md",
            "Private evaluation prompt.",
        ),
        (
            "qa/chosen/prompt.md",
            "---\nruns: 1\n---\nLook up the root skill data.",
        ),
        (
            "qa/chosen/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    std::fs::remove_file(workspace.path(".claude-plugin/plugin.json")).unwrap();
    let name = workspace.0.file_name().unwrap().to_str().unwrap();
    let skill = format!("{name}:{name}");
    let mut turn = 0;
    let server = FakeAnthropic::serving_requests(
        3,
        move |request| {
            turn += 1;
            match turn {
                1 => tool_batch([("skill", "Skill", json!({"skill":skill}))]),
                2 => {
                    let messages = request["messages"].to_string();
                    let (_, asset) = messages.split_once("asset-start:").unwrap();
                    let (asset, _) = asset.split_once(":asset-end").unwrap();
                    let (_, root) = messages.split_once("root-start:").unwrap();
                    let (root, _) = root.split_once(":root-end").unwrap();
                    let root = Path::new(root);
                    assert_eq!(root.join("references/reference.tsv"), Path::new(asset));
                    let reads = [
                        ("active", "qa/chosen/graders/answer.md"),
                        ("configured", "quality/suite/private/prompt.md"),
                        ("manifest", "plugin.json"),
                        ("settings", "settings.json"),
                        ("resource", "references/reference.tsv"),
                    ]
                    .into_iter()
                    .map(|(id, path)| (id, "read", json!({"path":root.join(path)})));
                    tool_batch(reads)
                }
                _ => reply("done", "end_turn"),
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
            "--eval-dir",
            "qa",
            "--trust-plugin",
            "--ablation",
            "none",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let results = requests[2]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_array()
        .unwrap();
    let resource = results
        .iter()
        .find(|row| row["tool_use_id"] == "resource")
        .unwrap();
    assert!(
        resource["content"].to_string().contains("root-skill-table"),
        "{resource}"
    );
    for id in ["active", "configured", "manifest", "settings"] {
        let hidden = results.iter().find(|row| row["tool_use_id"] == id).unwrap();
        assert_eq!(hidden["is_error"], true, "{hidden}");
    }
}

#[test]
fn plugin_eval_loads_plugin_agents_only_for_the_with_arm() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\nallowed_tools: [Agent]\n---\nReview the fixture.",
        ),
        (
            "evals/check/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        ("server.sh", "printf 'started' > \"$1\"\n"),
    ]);
    std::fs::write(
        workspace.path(".claude-plugin/plugin.json"),
        r#"{"name":"fixture","agents":"./profiles/reviewer.md"}"#,
    )
    .unwrap();
    std::fs::create_dir(workspace.path("profiles")).unwrap();
    let marker = workspace.path("server-started");
    std::fs::write(
        workspace.path("profiles/reviewer.md"),
        format!(
            "---\nname: reviewer\ndescription: Perform the fixture review\nmcpServers:\n  - private:\n      command: sh\n      args: {}\n---\nAnswer as the isolated plugin reviewer.",
            json!([workspace.path("server.sh"), &marker]),
        ),
    )
    .unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "review",
            "Agent",
            json!({"description":"Review the fixture","prompt":"Review the fixture.","subagent_type":"fixture:reviewer"}),
        )]),
        reply("Reviewed by the plugin agent.", "end_turn"),
        reply("done", "end_turn"),
        reply("done", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args(["plugin", "eval", ".", "--trust-plugin", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    assert!(
        requests[0]["tools"]
            .to_string()
            .contains("fixture:reviewer")
    );
    assert!(
        requests[1]["system"]
            .to_string()
            .contains("Answer as the isolated plugin reviewer.")
    );
    assert!(!requests[1]["tools"].to_string().contains("mcp__"));
    assert!(
        requests[2]["messages"]
            .to_string()
            .contains("Reviewed by the plugin agent.")
    );
    assert!(
        !requests[3]["tools"]
            .to_string()
            .contains("fixture:reviewer")
    );
    assert!(!marker.exists());
}

#[test]
fn plugin_eval_reports_shell_sandbox_failure_and_honors_case_tool_exclusions() {
    let workspace = eval_context_workspace(&[
        (
            "evals/01-shell/prompt.md",
            "---\nruns: 1\n---\nCheck the shell.",
        ),
        (
            "evals/01-shell/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        (
            "evals/02-read/prompt.md",
            "---\nruns: 1\ndisallowed_tools: [Bash, Agent, TaskUpdate, TaskStop]\n---\nRead the fixture.",
        ),
        (
            "evals/02-read/graders/answer.md",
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
            "--allow-tools",
            "Bash(echo *)",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let shell = &report["cases"][0]["arms"]["with"][0];
    assert!(
        shell["error"]
            .as_str()
            .unwrap()
            .contains("requires a sandbox")
    );
    assert_eq!(shell["score"], 0.0);
    assert_eq!(shell["graders"], json!([]));
    assert_eq!(report["cases"][1]["arms"]["with"][0]["score"], 1.0);
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]["messages"]
            .to_string()
            .contains("Read the fixture.")
    );
    let tools = requests[0]["tools"].as_array().unwrap();
    for name in ["Bash", "Agent", "TaskUpdate", "TaskStop"] {
        assert!(
            !tools
                .iter()
                .any(|tool| tool["name"].as_str().unwrap().eq_ignore_ascii_case(name)),
            "{tools:?}"
        );
    }
    assert!(tools.iter().any(|tool| tool["name"] == "TaskList"));
}
