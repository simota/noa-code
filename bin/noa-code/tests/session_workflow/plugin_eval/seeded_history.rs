use super::support::eval_context_workspace;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use serde_json::{Value, json};

#[test]
fn plugin_eval_dispatches_resume_hooks_for_a_seeded_transcript() {
    let workspace = eval_context_workspace(&[
        (
            "hooks/hooks.json",
            r#"{"hooks":{"SessionStart":[{"matcher":"startup","hooks":[{"type":"command","command":"touch startup.txt"}]},{"matcher":"resume","hooks":[{"type":"command","command":"touch resumed.txt; printf 'resume hook context'"}]}]}}"#,
        ),
        (
            "evals/check/case.yaml",
            "schema_version: '1.1'\nname: check\nruns: 1\ncontext: {history_file: earlier.jsonl}\n",
        ),
        (
            "evals/check/earlier.jsonl",
            concat!(
                r#"{"type":"user","message":{"role":"user","content":"Earlier task"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Earlier answer"}]}}"#,
                "\n",
            ),
        ),
        ("evals/check/prompt.md", "What comes next?"),
        (
            "evals/check/graders/resumed.md",
            "---\ntype: file_exists\npath: resumed.txt\n---\n",
        ),
        (
            "evals/check/graders/no-startup.md",
            "---\ntype: file_exists\npath: startup.txt\nexists: false\n---\n",
        ),
    ]);
    let server = FakeAnthropic::answering(&["done"]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args(["plugin", "eval", ".", "--trust-plugin", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["cases"][0]["arms"]["with"][0]["score"], 1.0);
    assert!(report["cases"][0]["arms"].get("without").is_none());
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].to_string().contains("resume hook context"));
}

#[test]
fn plugin_eval_rejects_invalid_child_history_before_running_session_hooks() {
    let workspace = eval_context_workspace(&[
        (
            "hooks/hooks.json",
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch hook-ran"}]}]}}"#,
        ),
        ("invalid.json", "not a transcript"),
    ]);
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "synthetic-history-fixture")
        .args([
            "-p",
            "--restricted",
            "--no-session-persistence",
            "--plugin-dir",
        ])
        .arg(&workspace.0)
        .args(["--eval-history", "invalid.json", "Say done."])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    assert!(text(&output).1.contains("Cannot load eval history"));
    assert!(!workspace.path("hook-ran").exists());
}

#[test]
fn plugin_eval_resumes_prior_messages_and_compares_a_reference_transcript() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/case.yaml",
            "schema_version: '1.1'\nname: check\nruns: 1\ncontext:\n  history_file: earlier.jsonl\n",
        ),
        ("evals/check/prompt.md", "What comes next?"),
        (
            "evals/check/earlier.jsonl",
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Earlier task\"}}\n{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"name\":\"Read\",\"id\":\"toolu_prior\",\"input\":{\"file_path\":\"source.txt\"}}]}}\n{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_prior\",\"content\":\"Historical tool result\"}]}}\n{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Earlier answer\"}]}}\n",
        ),
        (
            "evals/check/reference.jsonl",
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":\"Reference explanation\"}}\n",
        ),
        (
            "evals/check/graders/compare.md",
            "---\ntype: baseline\nbaseline_file: reference.jsonl\n---\nCheck the accuracy of the explanation.",
        ),
    ]);
    let server = FakeAnthropic::serving(vec![
        reply("Candidate explanation", "end_turn"),
        reply("PASS", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args(["plugin", "eval", ".", "--trust-plugin", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let messages = requests[0]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 5);
    assert!(messages[0]["content"].to_string().contains("Earlier task"));
    assert!(messages[1]["content"].to_string().contains("toolu_prior"));
    assert!(
        messages[2]["content"]
            .to_string()
            .contains("Historical tool result")
    );
    assert!(
        messages[3]["content"]
            .to_string()
            .contains("Earlier answer")
    );
    assert!(
        messages[4]["content"]
            .to_string()
            .contains("What comes next?")
    );
    assert!(!requests[0].to_string().contains("Reference explanation"));
    let judge = requests[1]["messages"].to_string();
    assert!(judge.contains("Reference explanation"));
    assert!(judge.contains("Candidate explanation"));
    assert!(judge.contains("Check the accuracy of the explanation."));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let case = &report["cases"][0];
    assert_eq!(
        case["graders"][0]["config"],
        json!({
            "baseline_file":"reference.jsonl",
            "criteria":"Check the accuracy of the explanation.",
        })
    );
    assert_eq!(
        case["arms"]["with"][0]["graders"][0]["evidence"]["votes"],
        json!(["PASS"])
    );
    assert!(!text(&output).0.contains("Reference explanation"));
    assert_eq!(
        report["cases"][0]["arms"]["with"][0]["graders"][0]["passed"],
        true
    );
    assert!(report["cases"][0]["arms"].get("without").is_none());
}

#[test]
fn plugin_eval_additional_fixture_directories_are_read_only_even_with_write_grants() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/case.yaml",
            "schema_version: '1.1'\nname: check\nruns: 1\ncontext:\n  add_dirs: [resources]\n",
        ),
        ("evals/check/prompt.md", "Use resources/data.txt."),
        ("evals/check/resources/data.txt", "Fixture value"),
        (
            "evals/check/graders/output.md",
            "---\ntype: file_exists\npath: output.txt\n---\n",
        ),
    ]);
    let server = FakeAnthropic::serving(vec![
        tool_batch([("read", "read", json!({"path":"resources/data.txt"}))]),
        tool_batch([
            (
                "protected",
                "write",
                json!({"path":"resources/new.txt","content":"forbidden"}),
            ),
            (
                "allowed",
                "write",
                json!({"path":"output.txt","content":"allowed"}),
            ),
        ]),
        reply("done", "end_turn"),
    ]);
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
            "--allow-tools",
            "Write",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let calls = server.requests();
    assert!(calls[1]["messages"].to_string().contains("Fixture value"));
    let messages = calls[2]["messages"].as_array().unwrap();
    let results: Vec<_> = messages
        .iter()
        .flat_map(|msg| msg["content"].as_array().into_iter().flatten())
        .filter(|block| block["type"] == "tool_result")
        .collect();
    let denied = results
        .iter()
        .find(|block| block["tool_use_id"] == "protected")
        .unwrap();
    assert_eq!(denied["is_error"], true, "{denied}");
    let allowed = results
        .iter()
        .find(|block| block["tool_use_id"] == "allowed")
        .unwrap();
    assert_ne!(allowed["is_error"], true, "{allowed}");
    assert!(!workspace.path("evals/check/resources/new.txt").exists());
}
