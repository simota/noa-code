use super::*;

#[test]
fn model_behavior_changes_capabilities_without_changing_the_request_model() {
    let mut client = AnthropicClient::new("fixture-api-key".into(), DEFAULT_BASE_URL.into());
    client.model = "gateway/legacy-fixture".into();
    client.effort = "max".into();
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    let legacy = client.clone().with_model_behavior(ModelBehavior {
        reference: Some("claude-sonnet-4-5".into()),
        supported_capabilities: None,
    });
    let body = legacy.body(&request);
    assert_eq!(body["model"], "gateway/legacy-fixture");
    assert_eq!(body["thinking"]["type"], "enabled");
    assert!(body.get("output_config").is_none());
    assert!(legacy.request_betas(&body, true).contains(INTERLEAVED_BETA));

    let declared = client.clone().with_model_behavior(ModelBehavior {
        reference: None,
        supported_capabilities: Some("effort,xhigh_effort,thinking".into()),
    });
    let body = declared.body(&request);
    assert_eq!(body["model"], "gateway/legacy-fixture");
    assert_eq!(body["thinking"]["type"], "enabled");
    assert_eq!(body["output_config"]["effort"], "xhigh");
    assert!(
        !declared
            .request_betas(&body, true)
            .contains(INTERLEAVED_BETA)
    );

    let adaptive = client.with_model_behavior(ModelBehavior {
        reference: Some("claude-sonnet-4-5".into()),
        supported_capabilities: Some("thinking,adaptive_thinking".into()),
    });
    let body = adaptive.body(&request);
    assert_eq!(body["thinking"]["type"], "adaptive");
    assert!(body.get("output_config").is_none());
}

#[test]
fn extra_body_merges_into_messages_without_replacing_session_state() {
    let tool = ToolSpec {
        name: "Read".into(),
        description: String::new(),
        input_schema: json!({"type":"object"}),
    };
    let request = Request {
        system: "Use the active session instructions.",
        messages: &[Message {
            role: Role::User,
            blocks: vec![Block::Text("Review this file.".into())],
        }],
        tools: &[tool],
    };
    let Value::Object(extra) = json!({
        "inference_geo":"us",
        "max_tokens":1024,
        "metadata":{"user_id":"fixture"},
        "model":"another-model",
        "messages":[],
        "system":"replacement instructions",
        "tools":[],
        "stream":false,
        "speed":"fast",
        "fallbacks":[{"model":"another-model"}],
        "mcp_servers":[],
        "container":"another-container",
    }) else {
        unreachable!()
    };
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into());
    let mut expected = client.body(&request);
    expected["inference_geo"] = json!("us");
    expected["max_tokens"] = json!(1024);
    expected["metadata"] = json!({"user_id":"fixture"});
    let client = client.with_extra_body(extra);
    assert_eq!(client.body(&request), expected);

    let (builder, _) = client.model_request(
        &request,
        "/count_tokens",
        None,
        false,
        &RequestOverrides::default(),
    );
    let count = builder.build().unwrap();
    let body: Value = serde_json::from_slice(count.body().unwrap().as_bytes().unwrap()).unwrap();
    assert_eq!(body, client.request_body(&request));
}

#[test]
fn extended_context_suffix_stays_out_of_generation_and_token_count_requests() {
    let mut client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into());
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    let request_body = |client: &AnthropicClient, endpoint: &str| {
        let request = client
            .model_request(
                &request,
                endpoint,
                None,
                false,
                &RequestOverrides::default(),
            )
            .0
            .build()
            .unwrap();
        let value: Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert!(
            !request
                .headers()
                .get("anthropic-beta")
                .is_some_and(|value| value.to_str().unwrap().contains("context-1m"))
        );
        value
    };
    for model in ["claude-sonnet-4-6", "tenant/extended-sonnet"] {
        client.model = model.into();
        let plain = request_body(&client, "");
        client.model = format!("{model}[1m]");
        assert_eq!(request_body(&client, ""), plain);
        assert_eq!(request_body(&client, "/count_tokens")["model"], model);
        client.model = format!("{model}[1M]");
        assert_eq!(request_body(&client, ""), plain);
    }
}

#[tokio::test]
async fn additional_betas_reach_generation_and_token_counts_alongside_the_builtin_betas() {
    let extra = ["fixture-beta", "fixture-beta", "context-1m-2025-08-07"].map(str::to_owned);
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into())
        .with_betas(extra.to_vec(), None);
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    let expected = extra.join(",");
    for (suffix, header) in [
        ("", format!("{FALLBACK_BETA},{expected}")),
        ("/count_tokens", expected),
    ] {
        client
            .post_model_request(&request, suffix, None, |builder| {
                let built = builder.build().unwrap();
                assert_eq!(built.headers()["anthropic-beta"], header);
                std::future::ready(Ok(()))
            })
            .await
            .unwrap();
    }
}

#[test]
fn cache_lifetime_reaches_the_prompt_and_conversation_breakpoints() {
    let request = Request {
        system: "Rules",
        tools: &[],
        messages: &[],
    };
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into());
    let default = client.body(&request);
    assert_eq!(default["cache_control"], json!({"type":"ephemeral"}));
    let extended = client
        .clone()
        .with_cache_ttl(CacheTtl::OneHour)
        .body(&request);
    assert_eq!(
        extended["cache_control"],
        json!({"type":"ephemeral","ttl":"1h"})
    );
    assert_eq!(
        extended["system"][0]["cache_control"],
        extended["cache_control"]
    );
    let disabled = client.with_cache_ttl(CacheTtl::Disabled).body(&request);
    assert!(disabled.get("cache_control").is_none());
    assert_eq!(disabled["system"], "Rules");
}

#[test]
fn custom_system_prompt_boundary_creates_two_cache_breakpoints() {
    let request = Request {
        system: "Shared instructions.\r\n\r\n__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__\r\n\r\nTicket 42.\n__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__\nKeep this line and __SYSTEM_PROMPT_DYNAMIC_BOUNDARY__.",
        tools: &[],
        messages: &[],
    };
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into());
    let mut expected = json!([
        {"type":"text", "text":"Shared instructions."},
        {"type":"text", "text":"Ticket 42.\nKeep this line and __SYSTEM_PROMPT_DYNAMIC_BOUNDARY__."},
    ]);
    assert_eq!(client.request_body(&request)["system"], expected);
    assert_eq!(
        client
            .clone()
            .with_cache_ttl(CacheTtl::Disabled)
            .body(&request)["system"],
        expected
    );
    for block in expected.as_array_mut().unwrap() {
        block["cache_control"] = json!({"type":"ephemeral","ttl":"1h"});
    }
    assert_eq!(
        client.with_cache_ttl(CacheTtl::OneHour).body(&request)["system"],
        expected
    );
}

#[test]
fn thinking_options_use_caps_for_fixed_budgets_and_keep_model_capabilities() {
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    let mut client = AnthropicClient::new("k".into(), DEFAULT_BASE_URL.into());
    client.model = "claude-sonnet-4-6".into();
    client.max_tokens = 4_096;
    client.thinking = ThinkingConfig {
        mode: ThinkingMode::Enabled,
        budget: Some(1),
        display: Some(ThinkingDisplay::Summarized),
        ..ThinkingConfig::default()
    };
    let body = client.body(&request);
    assert_eq!(
        body["thinking"],
        json!({"type":"enabled","budget_tokens":1024,"display":"summarized"})
    );
    assert!(client.request_betas(&body, true).contains(INTERLEAVED_BETA));
    client.thinking.budget = Some(u32::MAX);
    assert_eq!(client.body(&request)["thinking"]["budget_tokens"], 4_095);
    client.thinking.mode = ThinkingMode::Auto;
    assert_eq!(client.body(&request)["thinking"]["type"], "adaptive");
    client.thinking.fixed_legacy = true;
    assert_eq!(client.body(&request)["thinking"]["type"], "enabled");

    client.model = "claude-opus-5-5".into();
    assert_eq!(
        client.body(&request)["thinking"],
        json!({"type":"adaptive","display":"summarized"})
    );
    client.thinking.mode = ThinkingMode::Disabled;
    assert_eq!(client.body(&request)["thinking"]["type"], "adaptive");
    client.model = "claude-opus-5".into();
    client.effort = "max".into();
    let body = client.body(&request);
    assert_eq!(body["thinking"], json!({"type":"disabled"}));
    assert_eq!(body["output_config"]["effort"], "high");
    client.model = "claude-haiku-4-5-20251001".into();
    client.thinking.mode = ThinkingMode::Auto;
    client.thinking.display = Some(ThinkingDisplay::Highlights);
    let body = client.body(&request);
    assert_eq!(
        body["thinking"],
        json!({"type":"enabled","budget_tokens":4095,"display":"omitted"})
    );
    assert!(body.get("output_config").is_none());
    client.thinking.omit = true;
    assert!(client.body(&request).get("thinking").is_none());
    let count = client
        .model_request(
            &request,
            "/count_tokens",
            None,
            false,
            &RequestOverrides::default(),
        )
        .0
        .build()
        .unwrap();
    assert!(
        serde_json::from_slice::<Value>(count.body().unwrap().as_bytes().unwrap())
            .unwrap()
            .get("thinking")
            .is_none()
    );
}

#[test]
fn count_token_requests_preserve_input_without_generation_parameters() {
    let client = AnthropicClient::new("test-key".into(), "https://example.test/nested/".into());
    let tools = [ToolSpec {
        name: "read".into(),
        description: "Read one file".into(),
        input_schema: json!({"type":"object"}),
    }];
    let messages = [Message {
        role: Role::User,
        blocks: vec![
            Block::Text("count this".into()),
            Block::Image(Image::from_base64("image/png", "YQ==").unwrap()),
        ],
    }];
    let request = client
        .model_request(
            &Request {
                system: "Use the workspace rules.",
                tools: &tools,
                messages: &messages,
            },
            "/count_tokens",
            None,
            false,
            &RequestOverrides::default(),
        )
        .0
        .build()
        .unwrap();
    assert_eq!(request.method(), reqwest::Method::POST);
    assert_eq!(request.url().path(), "/nested/v1/messages/count_tokens");
    assert_eq!(request.headers()["x-api-key"], "test-key");
    assert_eq!(request.headers()["anthropic-version"], API_VERSION);
    assert!(!request.headers().contains_key("anthropic-beta"));
    let body = request.body().unwrap().as_bytes().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(body).unwrap(),
        json!({
            "model":DEFAULT_MODEL,
            "system":"Use the workspace rules.",
            "thinking":{"type":"adaptive"},
            "tools":[{"name":"read","description":"Read one file","input_schema":{"type":"object"}}],
            "messages":[{"role":"user","content":[
                {"type":"text","text":"count this"},
                {"type":"image","source":{"type":"base64","media_type":"image/png","data":"YQ=="}}
            ]}],
        })
    );
}

#[test]
fn body_uses_adaptive_thinking_eager_tools_and_no_sampling_params() {
    let client = AnthropicClient::new("k".into(), DEFAULT_BASE_URL.into());
    let tools = [ToolSpec {
        name: "read".into(),
        description: "d".into(),
        input_schema: json!({"type": "object"}),
    }];
    let messages = [
        Message {
            role: Role::User,
            blocks: vec![Block::Text("hi".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "t".into(),
                name: "read".into(),
                input: json!({"path": "x"}),
            }],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "t".into(),
                content: "ok".into(),
                parts: Vec::new(),
                is_error: false,
            }],
        },
    ];
    let body = client.body(&Request {
        system: "sys",
        tools: &tools,
        messages: &messages,
    });
    assert_eq!(body["model"], "claude-opus-5-5");
    assert_eq!(body["cache_control"], json!({"type":"ephemeral"}));
    assert_eq!(
        body["system"],
        json!([{
            "type":"text", "text":"sys", "cache_control":{"type":"ephemeral"}
        }])
    );
    assert_eq!(body["thinking"], json!({"type": "adaptive"}));
    assert_eq!(body["output_config"]["effort"], "high");
    assert_eq!(body["tools"][0]["eager_input_streaming"], true);
    assert!(body.get("temperature").is_none());
    assert_eq!(body["messages"][1]["content"][0]["type"], "tool_use");
    assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "t");
}

#[test]
fn auto_effort_uses_the_api_default() {
    let mut client = AnthropicClient::new("k".into(), DEFAULT_BASE_URL.into());
    client.effort = "auto".into();
    let body = client.body(&Request {
        system: "sys",
        tools: &[],
        messages: &[],
    });
    assert!(body.get("output_config").is_none());
}

#[tokio::test]
async fn generation_observer_runs_for_model_requests_and_skips_token_counting() {
    let observed = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let client = AnthropicClient::new("fixture".into(), "invalid fixture endpoint".into())
        .with_generation_observer({
            let observed = observed.clone();
            move || {
                observed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        });
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    assert!(client.count_input_tokens(&request).await.is_err());
    assert_eq!(observed.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert!(client.send(&request, &mut |_| {}).await.is_err());
    assert_eq!(observed.load(std::sync::atomic::Ordering::Relaxed), 1);
}
