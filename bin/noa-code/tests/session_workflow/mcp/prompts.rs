use crate::support::cli::noa_code;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::mcp_fixtures::MCP_PROMPT_FIXTURE;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn print_mcp_discovers_paginated_prompt_commands_without_opening_a_model() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_PROMPT_FIXTURE).unwrap();
    let config = json!({"mcpServers":{"example":{"command":"sh","args":[script]}}}).to_string();
    let output = noa_code(
        None,
        &[
            "-p",
            "/mcp",
            "--output-format",
            "stream-json",
            "--verbose",
            "--mcp-config",
            &config,
            "--strict-mcp-config",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let events = text(&output)
        .0
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(events[0]["slash_commands"], json!(["example:check.docs"]));
    let result = events.last().unwrap();
    assert_eq!(result["num_turns"], 0);
    assert!(
        result["result"]
            .as_str()
            .unwrap()
            .contains("/example:check.docs  Check documentation")
    );
}

#[test]
fn print_mcp_prompt_validates_required_arguments_before_opening_a_model() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_PROMPT_FIXTURE).unwrap();
    let config = json!({"mcpServers":{"example":{"command":"sh","args":[script]}}}).to_string();
    let output = noa_code(
        None,
        &[
            "-p",
            "/example:check.docs",
            "--mcp-config",
            &config,
            "--strict-mcp-config",
        ],
        "",
    );
    assert!(!output.status.success());
    assert!(
        text(&output)
            .1
            .contains("Missing required MCP prompt argument: file")
    );
}

#[test]
fn both_mcp_prompt_spellings_expand_into_typed_model_input() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_PROMPT_FIXTURE).unwrap();
    let config = json!({"mcpServers":{"example":{"command":"sh","args":[script]}}}).to_string();
    let server = FakeAnthropic::answering(&["Reviewed.", "Reviewed."]);
    for command in [
        "/example:check.docs guide.md links",
        "/mcp__example__check.docs guide.md links",
    ] {
        let output = noa_code(
            Some(&server),
            &[
                "-p",
                command,
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--mcp-config",
                &config,
                "--strict-mcp-config",
                "--no-session-persistence",
            ],
            "",
        );
        assert!(output.status.success(), "{}", text(&output).1);
        assert!(text(&output).0.contains("Reviewed."));
    }
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    for request in requests {
        let blocks = request["messages"][0]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "text");
        assert!(
            blocks[0]["text"]
                .as_str()
                .unwrap()
                .ends_with("Check guide.md for broken links.")
        );
        assert_eq!(
            blocks[1],
            json!({"type":"text","text":"Example reference."})
        );
    }
}
