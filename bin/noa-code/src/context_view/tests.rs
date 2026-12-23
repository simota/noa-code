use super::*;
use noa_code_agent::SessionContext;
use noa_code_core::{Block, Message, Role, TokenUsage};
use serde_json::json;

#[test]
fn sdk_counts_latest_api_usage_and_delivered_messages_without_double_counting_replies() {
    let mut snapshot = Snapshot::measure(
        "start\n<project_instructions file=\"CLAUDE.md\">\nFixture memory.\n</project_instructions>",
        std::iter::once(ToolSpec {
            name: "mcp__fixture__inspect".into(),
            description: "Inspect one item".into(),
            input_schema: json!({"type":"object"}),
        }),
        Arc::default(),
    );
    let report = |snapshot: &Snapshot| {
        snapshot.report(&("example".into(), 200_000, Some(167_000)), true, None)
    };
    let before = report(&snapshot);
    assert!(before["apiUsage"].is_null());
    assert_eq!(before["memoryFiles"][0]["path"], "CLAUDE.md");
    assert_eq!(before["mcpTools"][0]["serverName"], "fixture");
    let user = Message {
        role: Role::User,
        blocks: vec![Block::Text("user".into())],
    };
    snapshot.append(&user);
    assert_eq!(
        report(&snapshot)["messageBreakdown"]["userMessageTokens"],
        1
    );
    snapshot.usage(TokenUsage {
        input_tokens: Some(100),
        output_tokens: Some(10),
        cache_read_input_tokens: Some(20),
        cache_write_input_tokens: Some(5),
        ..TokenUsage::default()
    });
    snapshot.append(&Message {
        role: Role::Assistant,
        blocks: vec![Block::ToolCall {
            id: "id".into(),
            name: "mcp__fixture__inspect".into(),
            input: json!({}),
        }],
    });
    assert_eq!(report(&snapshot)["totalTokens"], 135);
    snapshot.append(&Message {
        role: Role::User,
        blocks: vec![Block::ToolResult {
            call_id: "id".into(),
            content: "result".into(),
            parts: Vec::new(),
            is_error: false,
        }],
    });
    let after = report(&snapshot);
    assert_eq!(after["totalTokens"], 137);
    assert_eq!(after["autoCompactThreshold"], 167_000);
    let tool = &after["messageBreakdown"]["toolCallsByType"][0];
    assert_eq!(tool["name"], "mcp__fixture__inspect");
    assert!(tool["callTokens"].as_u64().unwrap() > 0);
    assert_eq!(tool["resultTokens"], 2);
    assert_eq!(
        snapshot.report(&("example".into(), 200_000, None), false, None)["totalTokens"],
        112
    );
}

#[test]
fn context_lists_imported_instruction_files_under_their_own_paths() {
    let system = concat!(
        "base\n<user_instructions file=\"CLAUDE.md\">\nuser body\n",
        "<imported_instructions file=\"notes.md\">\nimport body\n</imported_instructions>\n",
        "<imported_instructions file=\"extra.md\">\nsecond body\n</imported_instructions>\n",
        "</user_instructions>\nend",
    );
    let snapshot = Snapshot::measure(system, std::iter::empty(), Arc::default());
    assert_eq!(snapshot.system_without_memory.as_deref(), Some("base\nend"));
    assert_eq!(
        snapshot
            .memory_files
            .iter()
            .map(|file| file["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["CLAUDE.md", "notes.md", "extra.md"]
    );
    assert!(
        snapshot
            .memory_files
            .iter()
            .all(|file| file["type"] == "User")
    );
    assert_eq!(
        snapshot.memory_tokens,
        snapshot
            .memory_files
            .iter()
            .map(|file| file["tokens"].as_u64().unwrap())
            .sum::<u64>()
    );
    let context = SessionContext::default();
    let view = View {
        model: "example",
        provider: "anthropic",
        system,
        messages: &[],
        stop: None,
        context: &context,
    };
    assert_eq!(
        view.render(true, None).1["instruction_files"],
        json!(["CLAUDE.md", "notes.md", "extra.md"])
    );
}

#[test]
fn context_reports_anthropic_cache_tokens_without_double_counting_openai() {
    let context = SessionContext {
        usage: Some(TokenUsage {
            input_tokens: Some(100),
            output_tokens: Some(20),
            cache_read_input_tokens: Some(40),
            cache_write_input_tokens: Some(15),
            ..TokenUsage::default()
        }),
        ..SessionContext::default()
    };
    let view = View {
        model: "example",
        provider: "anthropic",
        system: "base\n\n<project_instructions file=\"CLAUDE.md\">\nbody\n</project_instructions>",
        messages: &[],
        stop: None,
        context: &context,
    };
    let (text, usage) = view.render(true, None);
    assert!(text.contains("Last reported input tokens: 155"));
    assert!(text.contains("Cache write input tokens: 15"));
    assert!(!text.contains("body"));
    assert_eq!(usage["instruction_files"], json!(["CLAUDE.md"]));
    let (_, usage) = View {
        provider: "openai",
        ..view
    }
    .render(false, None);
    assert_eq!(usage["input_tokens"], 100);
    assert!(!usage.as_object().unwrap().contains_key("instruction_files"));
}
