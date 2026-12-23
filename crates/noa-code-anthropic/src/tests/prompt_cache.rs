use super::*;
use noa_code_core::{PromptCache, Provider, decode_base64};

fn bedrock_client() -> AnthropicClient {
    let base = "https://fixture.invalid/bedrock";
    AnthropicClient::new("fixture".into(), base.into())
        .with_cloud_gateway(Some(
            CloudGateway::new(base, CloudGatewayProtocol::Bedrock).unwrap(),
        ))
        .with_auth_token("fixture-token".into())
}

fn wire_body(client: &AnthropicClient, request: &Request<'_>, suffix: &str) -> Value {
    let request = client
        .model_request(request, suffix, None, false, &RequestOverrides::default())
        .0
        .build()
        .unwrap();
    serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap()
}

fn breakpoint_count(value: &Value) -> usize {
    match value {
        Value::Object(fields) => {
            usize::from(fields.contains_key("cache_control"))
                + fields.values().map(breakpoint_count).sum::<usize>()
        }
        Value::Array(values) => values.iter().map(breakpoint_count).sum(),
        _ => 0,
    }
}

#[test]
fn static_prefix_reuses_fixed_instructions_without_writing_dynamic_suffixes() {
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into())
        .with_prompt_cache(PromptCache::StaticPrefix);
    let render = |system: &str| {
        client.body(&Request {
            system,
            tools: &[],
            messages: &[],
        })
    };
    let first = render("Shared rules\r\n__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__\r\nTicket 1");
    let next = render("Shared rules\n__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__\nTicket 2");
    assert_eq!(first["system"][0], next["system"][0]);
    assert_eq!(
        first["system"][0]["cache_control"],
        json!({"type":"ephemeral"})
    );
    assert_eq!(first["system"][1], json!({"type":"text","text":"Ticket 1"}));
    assert_eq!(next["system"][1], json!({"type":"text","text":"Ticket 2"}));
    assert!(first.get("cache_control").is_none());
    assert_eq!(breakpoint_count(&first), 1);
    assert_eq!(breakpoint_count(&render("Shared rules")), 1);
}

#[test]
fn a_dynamic_only_system_has_no_static_cache_write() {
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into())
        .with_prompt_cache(PromptCache::StaticPrefix);
    for system in [
        "__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__\nTicket 1",
        " \r\n__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__\r\nTicket 1",
        "__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__",
        "",
    ] {
        let body = client.body(&Request {
            system,
            tools: &[],
            messages: &[],
        });
        assert_eq!(breakpoint_count(&body), 0, "{body}");
    }
}

#[test]
fn tool_order_is_stable_for_generation_and_token_counts() {
    let spec = |name: &str| ToolSpec {
        name: name.into(),
        description: format!("Description for {name}"),
        input_schema: json!({"type":"object","properties":{"path":{"type":"string"}}}),
    };
    let tools = [spec("zeta"), spec("Read"), spec("mcp__fixture__lookup")];
    let shuffled = [tools[2].clone(), tools[0].clone(), tools[1].clone()];
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into());
    let request = Request {
        system: "Rules",
        tools: &tools,
        messages: &[],
    };
    let changed = Request {
        tools: &shuffled,
        ..request
    };
    assert_eq!(client.body(&request), client.body(&changed));
    assert_eq!(client.request_body(&request), client.request_body(&changed));
    assert_eq!(
        client.body(&request)["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["Read", "mcp__fixture__lookup", "zeta"]
    );
    assert_eq!(tools[0].name, "zeta");
}

#[test]
fn tool_search_keeps_one_canonical_order_for_active_and_deferred_definitions() {
    let spec = |name: &str| ToolSpec {
        name: name.into(),
        description: name.into(),
        input_schema: json!({"type":"object"}),
    };
    let tools = [spec("zeta"), spec("ToolSearch"), spec("Read")];
    let definitions = [spec("mcp__fixture__lookup"), spec("mcp__fixture__list")];
    let shuffled_tools = [tools[1].clone(), tools[2].clone(), tools[0].clone()];
    let shuffled_definitions = [definitions[1].clone(), definitions[0].clone()];
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into());
    let body = |tools: &[ToolSpec], definitions: &[ToolSpec]| {
        client.body_with_tool_search(
            &Request {
                system: "Rules",
                tools,
                messages: &[],
            },
            ToolSearchCatalog {
                search_name: "ToolSearch",
                definitions,
            },
        )
    };
    let first = body(&tools, &definitions);
    assert_eq!(first, body(&shuffled_tools, &shuffled_definitions));
    assert_eq!(
        first["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "Read",
            "ToolSearch",
            "mcp__fixture__list",
            "mcp__fixture__lookup",
            "zeta"
        ]
    );
    assert_eq!(first["tools"][2]["defer_loading"], true);
    assert_eq!(first["tools"][3]["defer_loading"], true);
    assert!(first["tools"][4].get("defer_loading").is_none());
}

#[test]
fn bedrock_caches_the_last_typed_block_without_changing_opaque_history() {
    let thinking = json!({"type":"thinking","thinking":"private","signature":"signed"});
    let opaque_text = json!({"type":"text","text":"Opaque replay"});
    let messages = vec![
        Message {
            role: Role::User,
            blocks: vec![Block::Text(" \n".into())],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Read the file".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![
                Block::Opaque {
                    provider: Provider::Anthropic,
                    raw: thinking.clone(),
                },
                Block::ToolCall {
                    id: "read-1".into(),
                    name: "Read".into(),
                    input: json!({"path":"a"}),
                },
            ],
        },
        Message {
            role: Role::User,
            blocks: vec![
                Block::Text("".into()),
                Block::ToolResult {
                    call_id: "read-1".into(),
                    content: "file contents".into(),
                    parts: Vec::new(),
                    is_error: false,
                },
                Block::AdvisorThinkingBinding(AdvisorThinkingBinding {
                    model: None,
                    drop_mismatched: false,
                }),
                Block::Text("\n".into()),
            ],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![
                Block::Opaque {
                    provider: Provider::Anthropic,
                    raw: thinking.clone(),
                },
                Block::Opaque {
                    provider: Provider::Anthropic,
                    raw: opaque_text.clone(),
                },
            ],
        },
    ];
    let original = messages.clone();
    let request = Request {
        system: "Shared rules\n__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__\nSession rules",
        tools: &[],
        messages: &messages,
    };
    let client = bedrock_client().with_cache_ttl(CacheTtl::OneHour);
    let body = wire_body(&client, &request, "");
    let mut expected = json!(messages.iter().filter_map(message_json).collect::<Vec<_>>());
    expected[2]["content"][0]["cache_control"] = json!({"type":"ephemeral","ttl":"1h"});
    assert_eq!(body["messages"], expected);
    assert_eq!(messages, original);
    assert_eq!(body["messages"][1]["content"][0], thinking);
    assert_eq!(body["messages"][3]["content"][1], opaque_text);
    assert!(body.get("cache_control").is_none());
    assert_eq!(breakpoint_count(&body), 3);
}

#[test]
fn bedrock_marks_supported_content_blocks_and_skips_empty_messages() {
    let blocks = [
        Block::Text("task".into()),
        Block::ModelContext("context".into()),
        Block::Image(Image::from_base64("image/png", "YQ==").unwrap()),
        Block::Pdf(Pdf::from_base64("fixture.pdf".into(), "JVBERi0xLjQK").unwrap()),
        Block::ToolCall {
            id: "call".into(),
            name: "Read".into(),
            input: json!({}),
        },
        Block::ToolResult {
            call_id: "call".into(),
            content: String::new(),
            parts: Vec::new(),
            is_error: false,
        },
    ];
    let client = bedrock_client();
    for block in blocks {
        let messages = [
            Message {
                role: if matches!(block, Block::ToolCall { .. }) {
                    Role::Assistant
                } else {
                    Role::User
                },
                blocks: vec![block],
            },
            Message {
                role: Role::User,
                blocks: vec![Block::Text(" ".into())],
            },
        ];
        let body = client.body(&Request {
            system: "",
            tools: &[],
            messages: &messages,
        });
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
        assert_eq!(
            body["messages"][0]["content"][0]["cache_control"],
            json!({"type":"ephemeral"})
        );
        assert_eq!(breakpoint_count(&body), 1);
    }
}

#[test]
fn bedrock_skips_history_writes_for_static_disabled_and_token_count_requests() {
    let messages = [Message {
        role: Role::User,
        blocks: vec![Block::Text("changing task".into())],
    }];
    let request = Request {
        system: "Shared rules\n__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__\nSession rules",
        tools: &[],
        messages: &messages,
    };
    let client = bedrock_client();
    let static_body = wire_body(
        &client.clone().with_prompt_cache(PromptCache::StaticPrefix),
        &request,
        "",
    );
    assert_eq!(breakpoint_count(&static_body), 1);
    assert!(
        static_body["messages"][0]["content"][0]
            .get("cache_control")
            .is_none()
    );
    let disabled = wire_body(
        &client.clone().with_cache_ttl(CacheTtl::Disabled),
        &request,
        "",
    );
    assert_eq!(breakpoint_count(&disabled), 0);
    let count = wire_body(&client, &request, "/count_tokens");
    let encoded = count["input"]["invokeModel"]["body"].as_str().unwrap();
    let counted: Value = serde_json::from_slice(&decode_base64(encoded).unwrap()).unwrap();
    assert_eq!(breakpoint_count(&counted), 0);
}

#[test]
fn native_and_mantle_requests_keep_automatic_conversation_caching() {
    let base = "https://fixture.invalid";
    let messages = [Message {
        role: Role::User,
        blocks: vec![Block::Text("task".into())],
    }];
    let request = Request {
        system: "Rules",
        tools: &[],
        messages: &messages,
    };
    for client in [
        AnthropicClient::new("fixture".into(), base.into()),
        AnthropicClient::new("fixture".into(), base.into()).with_cloud_gateway(Some(
            CloudGateway::new(base, CloudGatewayProtocol::Mantle).unwrap(),
        )),
    ] {
        let body = wire_body(&client, &request, "");
        assert_eq!(body["cache_control"], json!({"type":"ephemeral"}));
        assert!(
            body["messages"][0]["content"][0]
                .get("cache_control")
                .is_none()
        );
    }
}

#[test]
fn explicit_opaque_cache_policies_keep_their_ttls_and_breakpoint_budget() {
    let blocks = (0..4).map(|index| Block::Opaque {
        provider: Provider::Anthropic,
        raw: json!({"type":"text","text":format!("part {index}"),"cache_control":{"type":"ephemeral"}}),
    }).collect();
    let messages = [Message {
        role: Role::User,
        blocks,
    }];
    let request = Request {
        system: "Shared rules\n__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__\nSession rules",
        tools: &[],
        messages: &messages,
    };
    for client in [
        bedrock_client(),
        AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into()),
    ] {
        let body = client.with_cache_ttl(CacheTtl::OneHour).body(&request);
        assert_eq!(body["messages"][0], message_json(&messages[0]).unwrap());
        assert_eq!(breakpoint_count(&body), 4);
        assert!(body.get("cache_control").is_none());
    }
}

#[test]
fn bedrock_does_not_mark_opaque_blocks_when_no_typed_target_exists() {
    let raw = json!({"type":"thinking","thinking":"private","signature":"signed"});
    let messages = [Message {
        role: Role::Assistant,
        blocks: vec![Block::Opaque {
            provider: Provider::Anthropic,
            raw: raw.clone(),
        }],
    }];
    let body = bedrock_client().body(&Request {
        system: "Rules",
        tools: &[],
        messages: &messages,
    });
    assert_eq!(body["messages"][0]["content"][0], raw);
    assert_eq!(breakpoint_count(&body), 1);
    assert!(body.get("cache_control").is_none());
}
