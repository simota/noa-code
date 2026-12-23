use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use noa_code_agent::InstructionSources;
use noa_code_core::{Block, ToolContext};
use noa_code_tools::{PermissionMode, mcp};
use serde_json::{Value, json};

use crate::mcp::catalog::Catalog;
use crate::mcp::definition::Definition;
use crate::mcp::*;
use crate::settings::Settings;
use crate::tool_selection::Selection;

#[tokio::test]
async fn max_mcp_description_length_caps_tool_descriptions_and_instructions() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let root = workspace.path();
    let long_desc = "d".repeat(20_000);
    let long_instructions = "i".repeat(10_000);
    let make_connector = |desc: String, instructions: String| {
        Arc::new(move || -> Box<dyn mcp::Connector> {
            struct LongConnector {
                desc: String,
                instructions: String,
            }
            struct LongTransport {
                desc: String,
                instructions: String,
                replies: std::collections::VecDeque<Value>,
            }
            impl mcp::Connector for LongConnector {
                fn open(&self) -> mcp::IoFuture<'_, Box<dyn mcp::Transport>> {
                    let transport = LongTransport {
                        desc: self.desc.clone(),
                        instructions: self.instructions.clone(),
                        replies: Default::default(),
                    };
                    Box::pin(async move { Ok(Box::new(transport) as Box<dyn mcp::Transport>) })
                }
            }
            impl mcp::Transport for LongTransport {
                fn send(&mut self, message: Value) -> mcp::IoFuture<'_, ()> {
                    if let Some(id) = message.get("id").cloned() {
                        let result = match message["method"].as_str() {
                            Some("initialize") => json!({
                                "protocolVersion":"2025-11-25",
                                "capabilities":{"tools":{}},
                                "instructions": self.instructions,
                                "serverInfo":{"name":"long","version":"1"}
                            }),
                            Some("tools/list") => json!({
                                "tools":[{
                                    "name":"inspect",
                                    "description": self.desc,
                                    "inputSchema":{"type":"object"}
                                }]
                            }),
                            _ => json!({}),
                        };
                        self.replies
                            .push_back(json!({"jsonrpc":"2.0","id":id,"result":result}));
                    }
                    Box::pin(async { Ok(()) })
                }
                fn receive(&mut self) -> mcp::IoFuture<'_, Value> {
                    let reply = self.replies.pop_front();
                    Box::pin(async move {
                        match reply {
                            Some(value) => Ok(value),
                            None => std::future::pending().await,
                        }
                    })
                }
            }
            Box::new(LongConnector {
                desc: desc.clone(),
                instructions: instructions.clone(),
            })
        })
    };
    let load = |env_val: Option<&str>| {
        let mut env = serde_json::Map::new();
        if let Some(val) = env_val {
            env.insert("CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH".into(), json!(val));
        }
        Settings::load_with_policy(
            root,
            None,
            InstructionSources::default(),
            Some((
                std::ffi::OsString::new(),
                json!({"env": env}).as_object().unwrap().clone(),
            )),
            crate::settings::managed::PluginPolicy::default(),
        )
        .unwrap()
    };

    let connect = |settings: Settings| {
        let mut catalog = Catalog::default().with_environment(&settings);
        catalog.test_connector = Some(make_connector(long_desc.clone(), long_instructions.clone()));
        catalog.definitions.insert(
            "long".into(),
            Definition::new(json!({"command":"sh"}), "local", false).unwrap(),
        );
        async move {
            catalog
                .connect(
                    root,
                    &settings.permissions,
                    PermissionMode::Full,
                    &Selection::defaults(),
                    &settings.mcp,
                    (|_| true, |_| true),
                )
                .await
        }
    };

    for bad in [None, Some("0"), Some("-5"), Some("12px"), Some(" 100")] {
        let connections = connect(load(bad)).await;
        let upfront = connections.model_tools();
        assert_eq!(upfront[0].spec().description.chars().count(), 4_096);
        let mut deferred = search::Session::default();
        deferred.prepare(search::Mode::Deferred, &[]);
        let tool_search = deferred
            .request_tools(&connections)
            .into_iter()
            .find(|t| t.spec().name == "ToolSearch")
            .unwrap();
        let _ = tool_search
            .run(
                json!({"query":"select:mcp__long__inspect"}),
                &ToolContext {
                    cwd: root.to_owned(),
                },
            )
            .await;
        let loaded = deferred
            .request_tools(&connections)
            .into_iter()
            .find(|t| t.spec().name == "mcp__long__inspect")
            .unwrap();
        assert_eq!(loaded.spec().description.chars().count(), 16_384);
        let mut instructions = BTreeMap::new();
        connections.collect_instructions(
            &BTreeSet::from(["mcp__long__inspect"]),
            true,
            &mut instructions,
        );
        let Block::ModelContext(text) = instructions["long"].as_ref().unwrap() else {
            panic!("expected model context");
        };
        let body = text
            .strip_prefix("<mcp-server-instructions source=\"long\">\n")
            .unwrap()
            .strip_suffix("\n</mcp-server-instructions>")
            .unwrap();
        assert_eq!(body.chars().count(), 4_096);
    }

    let connections = connect(load(Some("128"))).await;
    assert_eq!(
        connections.model_tools()[0]
            .spec()
            .description
            .chars()
            .count(),
        128
    );
    let mut instructions = BTreeMap::new();
    connections.collect_instructions(
        &BTreeSet::from(["mcp__long__inspect"]),
        true,
        &mut instructions,
    );
    let Block::ModelContext(text) = instructions["long"].as_ref().unwrap() else {
        panic!("expected model context");
    };
    let body = text
        .strip_prefix("<mcp-server-instructions source=\"long\">\n")
        .unwrap()
        .strip_suffix("\n</mcp-server-instructions>")
        .unwrap();
    assert_eq!(body.chars().count(), 128);
}

#[tokio::test]
async fn sdk_mcp_no_prefix_skips_prefix_for_sdk_servers_only() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let root = workspace.path();
    let run_case = |no_prefix: bool| async move {
        let (host, mut wire) = sdk::channel();
        let server_task = tokio::spawn(async move {
            while let Some(outbound) = wire.outbound().await {
                if let sdk::Outbound::Request { request, reply, .. } = outbound {
                    let method = request["message"]["method"].as_str();
                    let id = request["message"]["id"].clone();
                    let result = match method {
                        Some("initialize") => json!({
                            "protocolVersion":"2025-11-25",
                            "capabilities":{"tools":{}},
                            "serverInfo":{"name":"sdk-srv","version":"1"}
                        }),
                        Some("tools/list") => json!({
                            "tools":[{
                                "name":"custom_action",
                                "description":"SDK tool",
                                "inputSchema":{"type":"object"}
                            }]
                        }),
                        _ => json!({}),
                    };
                    let _ = reply.send(Ok(json!({
                        "mcp_response":{"jsonrpc":"2.0","id":id,"result":result}
                    })));
                }
            }
        });
        let env = if no_prefix {
            json!({"CLAUDE_AGENT_SDK_MCP_NO_PREFIX":"1"})
        } else {
            json!({})
        };
        let settings = Settings::load_with_policy(
            root,
            None,
            InstructionSources::default(),
            Some((
                std::ffi::OsString::new(),
                json!({"env": env}).as_object().unwrap().clone(),
            )),
            crate::settings::managed::PluginPolicy::default(),
        )
        .unwrap();
        let mut catalog = Catalog::default()
            .with_environment(&settings)
            .with_sdk_host(Some(host));
        catalog.definitions.insert(
            "sdk_srv".into(),
            Definition::new(json!({"type":"sdk","name":"sdk_srv"}), "dynamic", false).unwrap(),
        );
        let connections = catalog
            .connect(
                root,
                &settings.permissions,
                PermissionMode::Full,
                &Selection::defaults(),
                &settings.mcp,
                (|_| true, |_| true),
            )
            .await;
        for attempt in connections.sdk_startup() {
            attempt.finish().await.unwrap();
        }
        let names: Vec<_> = connections
            .model_tools()
            .into_iter()
            .map(|tool| tool.spec().name)
            .collect();
        server_task.abort();
        names
    };

    assert_eq!(run_case(false).await, vec!["mcp__sdk_srv__custom_action"]);
    assert_eq!(run_case(true).await, vec!["custom_action"]);
}
