use async_trait::async_trait;
use noa_code_core::{
    Block, Request, Response, StopReason, Tool, ToolContext, ToolOutput, ToolResultPart,
    ToolSearchCatalog, ToolSpec,
};
use serde_json::Value;
use serde_json::json;

use super::support::{Echo, Log, agent, call};
use crate::*;

#[test]
fn cache_input_fingerprints_detect_definition_and_system_changes_independently() {
    let mut tools = [Echo.spec()];
    let signature = |system: &str, tools: &[ToolSpec]| {
        PromptCacheInputs::capture(
            &Request {
                system,
                tools,
                messages: &[],
            },
            None,
        )
    };
    let previous = signature("Planning instructions", &tools);
    assert_eq!(previous, signature("Planning instructions", &tools));

    let system_edit = signature("Implementation instructions", &tools);
    assert_eq!(system_edit.tools, previous.tools);
    assert_ne!(system_edit.system, previous.system);

    tools[0].input_schema = json!({"type":"object","properties":{"say":{"type":"string"}}});
    let tool_edit = signature("Planning instructions", &tools);
    assert_eq!(tool_edit.scope, previous.scope);
    assert_eq!(tool_edit.system, previous.system);
    assert_ne!(tool_edit.tools, previous.tools);

    tools[0].description = "Updated description".into();
    let description_edit = signature("Planning instructions", &tools);
    assert_eq!(description_edit.system, tool_edit.system);
    assert_ne!(description_edit.tools, tool_edit.tools);
}

#[test]
fn cache_input_fingerprints_ignore_order_but_keep_catalog_names_and_definitions() {
    let spec = |name: &str| ToolSpec {
        name: name.into(),
        ..Echo.spec()
    };
    let mut tools = [spec("read"), spec("ToolSearch")];
    let mut definitions = [spec("mcp__docs__read"), spec("mcp__docs__find")];
    let signature = |tools: &[ToolSpec], search_name: &str, definitions: &[ToolSpec]| {
        PromptCacheInputs::capture(
            &Request {
                system: "Fixed instructions",
                tools,
                messages: &[],
            },
            Some(ToolSearchCatalog {
                search_name,
                definitions,
            }),
        )
    };
    let original = signature(&tools, "ToolSearch", &definitions);
    tools.reverse();
    assert_eq!(original, signature(&tools, "ToolSearch", &definitions));
    definitions.reverse();
    assert_eq!(original, signature(&tools, "ToolSearch", &definitions));
    let renamed = signature(&tools, "FindTools", &definitions);
    assert_eq!(renamed.scope, original.scope);
    assert_eq!(renamed.system, original.system);
    assert_ne!(renamed.tools, original.tools);
    definitions[0].description = "Updated tool description".into();
    let described = signature(&tools, "ToolSearch", &definitions);
    assert_ne!(described.tools, original.tools);
    definitions[0].input_schema = json!({"type":"object","required":["path"]});
    assert_ne!(
        described.tools,
        signature(&tools, "ToolSearch", &definitions).tools,
    );
}

#[tokio::test]
async fn request_usage_attributes_only_the_mcp_results_just_consumed() {
    struct McpEcho(&'static str);

    #[async_trait]
    impl Tool for McpEcho {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.0.into(),
                ..Echo.spec()
            }
        }

        async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
            match self.0 {
                "mcp__validator__check" => ToolOutput {
                    parts: Box::new([ToolResultPart::McpServerError]),
                    ..ToolOutput::error("Invalid fixture input")
                },
                "mcp__private__fetch" => ToolOutput::rejected("Permission denied"),
                _ => Echo.run(input, cx).await,
            }
        }
    }

    let reply = |text: &str| Response {
        blocks: vec![Block::Text(text.into())],
        stop: StopReason::EndTurn,
        cached_input_tokens: Some(50),
    };
    let mut agent = agent(vec![
        Response {
            blocks: vec![
                call("a", "mcp__wiki__find", json!({"say":"Search result"})),
                call("b", "mcp__wiki__read", json!({"say":"Document"})),
                call("c", "mcp__storage__list", json!({"say":"Folder"})),
                call("d", "mcp__missing__call", json!({})),
                call("e", "mcp__validator__check", json!({})),
                call("f", "mcp__private__fetch", json!({})),
            ],
            stop: StopReason::ToolUse,
            cached_input_tokens: Some(30),
        },
        reply("Summary"),
        reply("Next answer"),
    ]);
    for name in [
        "mcp__wiki__find",
        "mcp__wiki__read",
        "mcp__storage__list",
        "mcp__validator__check",
        "mcp__private__fetch",
    ] {
        agent.tools.push(Box::new(McpEcho(name)));
    }
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("mcp-usage.jsonl");
    let mut session = Session::create(
        &path,
        SessionConfig {
            cwd: root.path().into(),
            provider: "anthropic".into(),
            model: "fixture".into(),
            effort: "high".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: "context".into(),
            agent: None,
        },
    )
    .unwrap();
    let outcome = agent
        .run_from(
            Some("Use the services"),
            Vec::new(),
            None,
            &mut Log::default(),
            Some(&mut session),
        )
        .await
        .unwrap();
    let before_restart = outcome.messages;
    drop(session);
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.messages, before_restart);
    let requests = &saved.context.prompt_cache.replies;
    let first_inputs = requests[0].inputs.expect("metered cache request inputs");
    assert_eq!(requests[1].inputs, Some(first_inputs));
    let mut session = Session::open(&path).unwrap();
    let outcome = agent
        .run_from(
            Some("Continue"),
            saved.messages,
            saved.stop,
            &mut Log::default(),
            Some(&mut session),
        )
        .await
        .unwrap();
    assert_eq!(outcome.final_text, "Next answer");
    drop(session);
    let history = std::fs::read_to_string(&path).unwrap();
    let attributions = history
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter_map(|record| {
            record
                .get("request_metrics")
                .map(|metrics| metrics["activity"]["mcp_servers"].clone())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        attributions,
        [
            json!([]),
            json!(["storage", "validator", "wiki"]),
            json!([])
        ]
    );
}
