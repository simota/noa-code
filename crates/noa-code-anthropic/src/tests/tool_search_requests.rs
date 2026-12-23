use super::*;

#[test]
fn tool_search_sends_a_stable_deferred_catalog_and_links_only_available_tools() {
    let spec = |name: &str| ToolSpec {
        name: name.into(),
        description: format!("Description for {name}"),
        input_schema: json!({"type":"object"}),
    };
    let search = spec("ToolSearch");
    let lookup = spec("mcp__fixture__lookup");
    let list = spec("mcp__fixture__list");
    let definitions = [list, lookup.clone()];
    let catalog = ToolSearchCatalog {
        search_name: "ToolSearch",
        definitions: &definitions,
    };
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into());
    let initial = [Message {
        role: Role::User,
        blocks: vec![Block::Text("Find a record.".into())],
    }];
    let tools = [search.clone()];
    let first = client.body_with_tool_search(
        &Request {
            system: "Rules",
            tools: &tools,
            messages: &initial,
        },
        catalog,
    );
    assert_eq!(first["tools"].as_array().unwrap().len(), 3);
    assert!(first["tools"][0]["defer_loading"].is_null());
    assert_eq!(first["tools"][1]["defer_loading"], true);
    assert_eq!(first["tools"][2]["defer_loading"], true);

    let messages = [
        initial[0].clone(),
        Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "search".into(),
                name: "ToolSearch".into(),
                input: json!({"query":"find a record"}),
            }],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "search".into(),
                content: json!({"matches":["mcp__fixture__lookup","mcp__removed__lookup"]})
                    .to_string(),
                parts: Vec::new(),
                is_error: false,
            }],
        },
    ];
    let loaded = [search, lookup];
    let request = Request {
        system: "Rules",
        tools: &loaded,
        messages: &messages,
    };
    let next = client.body_with_tool_search(&request, catalog);
    assert_eq!(next["tools"], first["tools"]);
    assert_eq!(
        next["messages"][2]["content"][0]["content"],
        json!([
            {"type":"tool_reference","tool_name":"mcp__fixture__lookup"}
        ])
    );
    let local = client.body(&request);
    assert_eq!(local["tools"].as_array().unwrap().len(), 2);
    assert_eq!(
        local["messages"][2]["content"][0]["content"],
        json!({"matches":["mcp__fixture__lookup","mcp__removed__lookup"]}).to_string()
    );

    let mut unrelated = messages.clone();
    unrelated[1].blocks[0] = Block::ToolCall {
        id: "search".into(),
        name: "mcp__fixture__list".into(),
        input: json!({}),
    };
    let unrelated_body = client.body_with_tool_search(
        &Request {
            messages: &unrelated,
            ..request
        },
        catalog,
    );
    assert_eq!(
        unrelated_body["messages"][2]["content"][0]["content"],
        local["messages"][2]["content"][0]["content"]
    );

    let projected = client.body_with_tool_search(
        &Request {
            messages: &initial,
            ..request
        },
        catalog,
    );
    let restored = projected["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "mcp__fixture__lookup")
        .unwrap();
    assert!(restored["defer_loading"].is_null());
}

#[tokio::test]
async fn a_gateway_rejection_resends_a_locally_loaded_tool_as_an_ordinary_definition() {
    let spec = |name: &str| ToolSpec {
        name: name.into(),
        description: name.into(),
        input_schema: json!({"type":"object"}),
    };
    let active = [spec("ToolSearch"), spec("mcp__fixture__lookup")];
    let definitions = [active[1].clone(), spec("mcp__fixture__list")];
    let catalog = ToolSearchCatalog {
        search_name: "ToolSearch",
        definitions: &definitions,
    };
    let messages = [
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Find a record.".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "search".into(),
                name: "ToolSearch".into(),
                input: json!({"query":"lookup"}),
            }],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "search".into(),
                content: json!({"matches":["mcp__fixture__lookup"]}).to_string(),
                parts: Vec::new(),
                is_error: false,
            }],
        },
    ];
    let request = Request {
        system: "Rules",
        tools: &active,
        messages: &messages,
    };
    let client = AnthropicClient::new("fixture".into(), "https://example.test".into());
    let mut replies = [
        Err(ModelError::Http {
            status: 422,
            body: "unsupported tool_reference".into(),
            retry_after: None,
        }),
        Ok("ok"),
    ]
    .into_iter();
    let mut sent = Vec::new();
    let (answer, _, _) = client
        .post_model_request(&request, "/count_tokens", Some(catalog), |builder| {
            let req = builder.build().unwrap();
            assert_eq!(req.url().path(), "/v1/messages/count_tokens");
            sent.push(
                serde_json::from_slice::<Value>(req.body().unwrap().as_bytes().unwrap()).unwrap(),
            );
            std::future::ready(replies.next().unwrap())
        })
        .await
        .unwrap();
    assert_eq!(answer, "ok");
    assert_eq!(sent.len(), 2);
    assert!(sent[0]["stream"].is_null());
    assert_eq!(sent[0]["tools"].as_array().unwrap().len(), 3);
    assert_eq!(
        sent[0]["messages"][2]["content"][0]["content"][0]["type"],
        "tool_reference"
    );
    assert_eq!(sent[1]["tools"].as_array().unwrap().len(), 2);
    assert!(sent[1]["tools"][1]["defer_loading"].is_null());
    assert!(sent[1]["messages"][2]["content"][0]["content"].is_string());
}

#[tokio::test]
async fn schema_rejections_are_mapped_to_the_transmitted_tool_search_catalog() {
    let model_spec = |name: &str| ToolSpec {
        name: name.into(),
        description: name.into(),
        input_schema: json!({"type":"object","properties":{"query":{"type":"string"}}}),
    };
    let active = [model_spec("ToolSearch"), model_spec("read")];
    let too_long = format!("mcp__fixture__{}", "x".repeat(128));
    let definitions = [
        model_spec("mcp__fixture__zeta"),
        model_spec(&too_long),
        model_spec("mcp__fixture__alpha"),
    ];
    let catalog = ToolSearchCatalog {
        search_name: "ToolSearch",
        definitions: &definitions,
    };
    let messages = [Message {
        role: Role::User,
        blocks: vec![Block::Text("Find a record.".into())],
    }];
    let request = Request {
        system: "Rules",
        tools: &active,
        messages: &messages,
    };
    let notices = Arc::new(Mutex::new(Vec::new()));
    let logged = notices.clone();
    let client = AnthropicClient::new("fixture".into(), "https://example.test".into())
        .with_mcp_schema_retry_observer(move |name| logged.lock().unwrap().push(name.to_owned()));
    let failure = |position| ModelError::Http {
        status: 400,
        body: json!({"type":"error","error":{"type":"invalid_request_error",
            "message":format!("tools.{position}.custom.input_schema: JSON schema is invalid")}})
        .to_string(),
        retry_after: None,
    };
    let mut replies = [Err(failure(2)), Err(failure(1)), Ok("accepted")].into_iter();
    let mut sent: Vec<Value> = Vec::new();
    let (result, _, _) = client
        .post_model_request(&request, "", Some(catalog), |builder| {
            let request = builder.build().unwrap();
            sent.push(serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap());
            std::future::ready(replies.next().unwrap())
        })
        .await
        .unwrap();
    assert_eq!(result, "accepted");
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0]["tools"][1]["name"], "mcp__fixture__alpha");
    assert_eq!(sent[0]["tools"][2]["name"], "mcp__fixture__zeta");
    assert_eq!(sent[0]["tools"].as_array().unwrap().len(), 4);
    assert_eq!(sent[0]["tools"][2]["defer_loading"], true);
    let mut expected = sent[0].clone();
    let empty = json!({"type":"object","properties":{}});
    expected["tools"][2]["input_schema"] = empty.clone();
    assert_eq!(sent[1], expected);
    expected["tools"][1]["input_schema"] = empty;
    assert_eq!(sent[2], expected);
    assert_eq!(
        *notices.lock().unwrap(),
        ["mcp__fixture__zeta", "mcp__fixture__alpha"]
    );
}

#[tokio::test]
async fn a_rejected_empty_schema_is_returned_as_an_error_without_another_retry() {
    let spec = ToolSpec {
        name: "mcp__fixture__lookup".into(),
        description: String::new(),
        input_schema: json!({"type":"object","properties":{"query":{"type":"string"}}}),
    };
    let request = Request {
        system: "",
        tools: &[spec],
        messages: &[],
    };
    let client = AnthropicClient::new("fixture".into(), "https://example.test".into());
    let mut requests = 0;
    let result = client
        .post_model_request(&request, "", None, |_| {
            requests += 1;
            std::future::ready(Err::<(), _>(ModelError::Http {
                status: 400,
                body: json!({"error":{"type":"invalid_request_error",
                "message":"tools.0.input_schema: JSON schema is invalid"}})
                .to_string(),
                retry_after: None,
            }))
        })
        .await;
    assert!(matches!(result, Err(ModelError::Http { status: 400, .. })));
    assert_eq!(requests, 2);
}
