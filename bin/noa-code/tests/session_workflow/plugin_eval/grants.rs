use super::support::eval_context_workspace;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn plugin_eval_absolute_read_grants_allow_reads_and_search_without_granting_writes() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\n---\nRead the permitted fixture.",
        ),
        (
            "evals/check/graders/check.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    let host = Workspace::new();
    let allowed = host.path("approved");
    std::fs::create_dir(&allowed).unwrap();
    let visible = allowed.join("visible.txt");
    let outside = host.path("ungranted.txt");
    let notebook = allowed.join("example.ipynb");
    std::fs::write(&visible, "visible fixture marker").unwrap();
    std::fs::write(&outside, "ungranted fixture marker").unwrap();
    std::fs::write(
        &notebook,
        r#"{"cells":[{"cell_type":"markdown","source":["Notebook fixture text"]}]}"#,
    )
    .unwrap();
    let alias = allowed.join("alias.txt");
    std::os::unix::fs::symlink(&outside, &alias).unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            ("allowed", "read", json!({"path": visible})),
            ("notebook", "read", json!({"path": notebook})),
            (
                "globbed",
                "glob",
                json!({"path": allowed, "pattern": "*.txt"}),
            ),
            (
                "grepped",
                "grep",
                json!({"path": allowed, "pattern": "fixture marker", "output_mode": "content"}),
            ),
            ("outside", "read", json!({"path": outside})),
            ("alias", "read", json!({"path": alias})),
            (
                "write",
                "write",
                json!({"path": visible, "content": "forbidden rewrite"}),
            ),
        ]),
        reply("done", "end_turn"),
    ]);
    let grant = format!("Read(/{}/**)", allowed.display());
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
            "--allow-tools",
            &grant,
            "Write",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let results = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|part| part["type"] == "tool_result")
        .collect::<Vec<_>>();
    let result = |id: &str| {
        *results
            .iter()
            .find(|part| part["tool_use_id"] == id)
            .unwrap()
    };
    assert!(
        result("allowed")["content"]
            .to_string()
            .contains("visible fixture marker"),
        "{results:?}"
    );
    assert!(
        result("notebook")["content"]
            .to_string()
            .contains("Notebook fixture text"),
        "{results:?}"
    );
    assert!(
        result("globbed")["content"]
            .to_string()
            .contains("visible.txt"),
        "{results:?}"
    );
    assert!(
        result("grepped")["content"]
            .to_string()
            .contains("visible fixture marker"),
        "{results:?}"
    );
    for id in ["outside", "alias", "write"] {
        assert_eq!(result(id)["is_error"], true, "{results:?}");
    }
    assert!(
        !result("globbed")["content"]
            .to_string()
            .contains("alias.txt")
    );
    assert!(
        !result("grepped")["content"]
            .to_string()
            .contains("ungranted fixture marker")
    );
    assert_eq!(
        std::fs::read_to_string(&visible).unwrap(),
        "visible fixture marker"
    );
}

#[test]
fn plugin_eval_unscoped_reads_remain_confined_to_the_workspace() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\n---\nCheck the path permissions.",
        ),
        (
            "evals/check/graders/check.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    let host = Workspace::new();
    let external = host.path("outside.txt");
    std::fs::write(&external, "do not expose this fixture").unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            ("read", "read", json!({"path": external})),
            ("glob", "glob", json!({"path": host.0, "pattern": "*.txt"})),
            (
                "grep",
                "grep",
                json!({"path": host.0, "pattern": "fixture"}),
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
            "--ablation",
            "none",
            "--json",
            "--allow-tools",
            "Read",
            "Glob",
            "Grep",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = server.requests();
    let results = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|part| part["type"] == "tool_result")
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 3);
    assert!(
        results.iter().all(|part| part["is_error"] == true),
        "{results:?}"
    );
}

#[test]
fn plugin_eval_web_grants_enforce_domains_and_account_for_fetch_spend() {
    let workspace = eval_context_workspace(&[
        (
            "evals/01-web/prompt.md",
            "---\nruns: 1\n---\nReview the public documentation.",
        ),
        (
            "evals/01-web/graders/check.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        (
            "evals/02-pending/prompt.md",
            "---\nruns: 1\n---\nCheck the second fixture.",
        ),
        (
            "evals/02-pending/graders/check.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    let web_reply = |content: Value, input_tokens| {
        let body = json!({"stop_reason":"end_turn","content":content,
            "usage":{"input_tokens":input_tokens,"output_tokens":3}})
        .to_string();
        format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            (
                "blocked",
                "WebFetch",
                json!({"url":"https://sub.docs.example/reference","prompt":"Read the page."}),
            ),
            (
                "fetch",
                "WebFetch",
                json!({"url":"https://docs.example/reference","prompt":"Read the page."}),
            ),
            (
                "search",
                "WebSearch",
                json!({"query":"fixture documentation","allowed_domains":["docs.example"]}),
            ),
        ]),
        web_reply(
            json!([
                {"type":"web_fetch_tool_result","tool_use_id":"srvtoolu_fetch","content":{
                    "type":"web_fetch_result","url":"https://docs.example/reference",
                    "content":{"type":"document","title":"Reference","source":{"type":"text","data":"Fixture source"}}
                }},
                {"type":"text","text":"Fetched fixture documentation."}
            ]),
            100_000,
        ),
        web_reply(
            json!([{"type":"web_search_tool_result","tool_use_id":"srvtoolu_search","content":[
                {"type":"web_search_result","url":"https://docs.example/reference","title":"Reference search result"}
            ]}]),
            10,
        ),
        reply("done", "end_turn"),
        reply("done", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .env("ANTHROPIC_DEFAULT_HAIKU_MODEL", "claude-haiku-4-5")
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--ablation",
            "none",
            "--model",
            "claude-sonnet-4-6",
            "--json",
            "--max-cost-usd",
            "0.05",
            "--allow-tools",
            "WEBFETCH(domain:docs.example)",
            "WebSearch",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["partialReason"], "cost_ceiling");
    assert_eq!(report["cases"][0]["arms"]["with"][0]["score"], 1.0);
    assert!(
        report["cases"][0]["arms"]["with"][0]["costUsd"]
            .as_f64()
            .unwrap()
            > 0.05
    );
    assert_eq!(report["cases"][1]["arms"]["with"], json!([]));
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[1]["tools"][0]["type"], "web_fetch_20250910");
    assert_eq!(
        requests[1]["tools"][0]["allowed_domains"],
        json!(["docs.example"])
    );
    assert_eq!(requests[2]["tools"][0]["type"], "web_search_20250305");
    let results = &requests[3]["messages"].as_array().unwrap().last().unwrap()["content"];
    let result = |id: &str| {
        results
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["tool_use_id"] == id)
            .unwrap()
    };
    assert_eq!(result("blocked")["is_error"], true);
    assert!(
        result("fetch")["content"]
            .to_string()
            .contains("Fetched fixture documentation")
    );
    assert!(
        result("search")["content"]
            .to_string()
            .contains("Reference search result")
    );
}

#[test]
fn plugin_eval_web_tools_require_cli_grants_and_respect_exclusions_and_disable_flags() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\nallowed_tools: [WebFetch, WebSearch]\ndisallowed_tools: [WebFetch]\n---\nCheck tool availability.",
        ),
        (
            "evals/check/graders/check.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    for args in [
        &[][..],
        &[
            "--allow-tools",
            "WebFetch",
            "WebSearch",
            "--disallow-tools",
            "WebSearch",
        ],
    ] {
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
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let tools = server.requests()[0]["tools"].to_string();
        assert!(
            !tools.contains("\"WebFetch\"") && !tools.contains("\"WebSearch\""),
            "{tools}"
        );
    }

    std::fs::write(
        workspace.path("evals/check/prompt.md"),
        "---\nruns: 1\n---\nCheck tool availability.",
    )
    .unwrap();
    let server = FakeAnthropic::answering(&["done"]);
    let output = noa_code_command(Some(&server), None)
        .env("CLAUDE_CODE_DISABLE_WEB_FETCH", "1")
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--ablation",
            "none",
            "--json",
            "--allow-tools",
            "WebFetch",
            "WebSearch",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let tools = server.requests()[0]["tools"].to_string();
    assert!(
        !tools.contains("\"WebFetch\"") && tools.contains("\"WebSearch\""),
        "{tools}"
    );
}

#[test]
fn plugin_eval_passes_scoped_exclusions_and_the_fable_model_to_the_candidate() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\nallowed_tools: [\"Write(./report.txt)\", WebFetch]\n---\nFetch the page.",
        ),
        (
            "evals/check/graders/check.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "blocked",
            "WebFetch",
            json!({"url":"https://blocked.example/page","prompt":"Read it"}),
        )]),
        reply("done", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_DEFAULT_FABLE_MODEL", "tenant-fable")
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--ablation",
            "none",
            "--model",
            "fable",
            "--allow-tools",
            "WebFetch",
            "Write(./report.txt)",
            "--disallow-tools",
            "WebFetch(domain:blocked.example)",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(
        !text(&output).1.contains("not granted"),
        "{:?}",
        text(&output)
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["model"], "tenant-fable");
    let result = requests[1]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| part["tool_use_id"] == "blocked")
        .unwrap();
    assert_eq!(result["is_error"], true, "{result}");
    assert!(
        result
            .to_string()
            .contains("denied by Claude Code settings"),
        "{result}"
    );
    assert!(
        requests[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "WebFetch"),
        "{}",
        requests[0]["tools"]
    );
}
