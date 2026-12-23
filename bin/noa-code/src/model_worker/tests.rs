use crate::api_key_helper::ApiKeyHelper;
use std::io::Cursor;

use noa_code_core::{AdvisorUsage, Block, Image, Pdf, Provider, StopReason, ToolResultPart};

use super::frame::MAX_CHUNK;
use super::server::{RequestOverrides, serve};
use super::*;

struct Fixture;

#[async_trait]
impl ModelClient for Fixture {
    async fn send(
        &self,
        _: &Request<'_>,
        _: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError> {
        Err(ModelError::Http {
            status: 429,
            body: "retry later".into(),
            retry_after: Some(Duration::from_secs(3)),
        })
    }

    async fn count_input_tokens_with_tool_search(
        &self,
        request: &Request<'_>,
        catalog: ToolSearchCatalog<'_>,
    ) -> Result<Option<u64>, ModelError> {
        assert_eq!(request.system, "Use the fixture tools.");
        assert_eq!(request.tools[0].name, "ToolSearch");
        assert_eq!(catalog.definitions[0].name, "mcp__fixture__lookup");
        assert_eq!(catalog.search_name, "ToolSearch");
        assert_eq!(request.messages[0].blocks, user_message().blocks);
        Ok(Some(22))
    }

    async fn send_with_tool_search(
        &self,
        request: &Request<'_>,
        catalog: ToolSearchCatalog<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        self.count_input_tokens_with_tool_search(request, catalog)
            .await?;
        on_text("Look");
        on_text("up");
        Ok((
            Response {
                blocks: vec![
                    Block::Opaque {
                        provider: Provider::Anthropic,
                        raw: json!({"type":"thinking","signature":"fixture"}),
                    },
                    Block::ToolCall {
                        id: "call-1".into(),
                        name: "mcp__fixture__lookup".into(),
                        input: json!({"query":"main"}),
                    },
                ],
                stop: StopReason::ToolUse,
                cached_input_tokens: Some(3),
            },
            TokenUsage {
                input_tokens: Some(22),
                cache_read_input_tokens: Some(3),
                output_tokens: Some(5),
                inference_geo: Some(InferenceGeo::Us),
                advisor_usage: Arc::from([AdvisorUsage {
                    model: "claude-opus-5-5".into(),
                    input_tokens: 11,
                    output_tokens: 7,
                    cache_read_input_tokens: 2,
                    cache_write_input_tokens: 8,
                    one_hour_cache_write_input_tokens: Some(8),
                }]),
                ..TokenUsage::default()
            },
        ))
    }
}

fn next_reply(input: &mut impl Read) -> Option<Reply> {
    read_frame(input)
        .unwrap()
        .map(|value| Reply::decode(value).unwrap())
}

fn user_message() -> Message {
    Message {
        role: Role::User,
        blocks: vec![
            Block::ModelContext("Use the current branch.".into()),
            Block::ToolResult {
                call_id: "read-1".into(),
                content: "Attached fixture.".into(),
                parts: vec![
                    ToolResultPart::Image(Image::from_base64("image/png", "YQ==").unwrap()),
                    ToolResultPart::Pdf(Pdf::from_base64("fixture.pdf".into(), "Yg==").unwrap()),
                ],
                is_error: false,
            },
        ],
    }
}

#[test]
fn private_worker_settings_carry_request_overrides_and_accept_legacy_frames() {
    let mut api = Api::new("fixture".into(), "https://example.test".into());
    api.extra_body.insert("inference_geo".into(), json!("us"));
    api.betas.push("fixture-beta-2026-01-01".into());
    api.custom_headers = "Authorization: Bearer worker-fixture".into();
    api.auth_token = "worker-token-fixture".into();
    api.network_environment
        .insert("API_TIMEOUT_MS".into(), "1000".into());
    api.request_class = noa_code_anthropic::RequestClass::Subagent;
    let behaviors = json!({"gateway-fixture": {"reference": "claude-opus-4-7", "supported_capabilities": "effort,thinking"}});
    let overrides = json!({"claude-sonnet-5-5": "tenant/sonnet"});
    api.read_model_configuration(&json!({
        "model_behaviors": behaviors,
        "model_overrides": overrides,
        "model_diagnostics": {"query_source":"agent:worker","debug_file":null},
        "max_output_tokens": 5_000
    }))
    .unwrap();
    api.key_helper = Some(Arc::new(ApiKeyHelper::new(
        "printf worker-fixture".into(),
        std::path::Path::new("/tmp"),
        50,
    )));
    let settings = Settings {
        backend: Backend::Anthropic,
        api,
        model: "claude-sonnet-5-5".into(),
        effort: "medium".into(),
        compaction: ClientCompaction::OnOverflow,
        thinking: ThinkingConfig::default(),
        cache_ttl: CacheTtl::FiveMinutes,
    };
    let mut frame = settings.encode();
    let decoded = Settings::decode(frame.clone()).unwrap();
    assert_eq!(decoded.compaction, ClientCompaction::OnOverflow);
    assert_eq!(decoded.api.extra_body, settings.api.extra_body);
    assert_eq!(decoded.api.betas, settings.api.betas);
    assert_eq!(decoded.api.custom_headers, settings.api.custom_headers);
    assert_eq!(decoded.api.auth_token, settings.api.auth_token);
    assert_eq!(
        decoded.api.network_environment,
        settings.api.network_environment
    );
    assert_eq!(decoded.api.request_class, settings.api.request_class);
    assert_eq!(
        decoded.api.model_diagnostics,
        settings.api.model_diagnostics
    );
    let mut decoded_configuration = json!({});
    decoded
        .api
        .write_model_configuration(&mut decoded_configuration);
    assert_eq!(decoded_configuration["model_behaviors"], behaviors);
    assert_eq!(decoded_configuration["model_overrides"], overrides);
    assert_eq!(decoded_configuration["max_output_tokens"], 5_000);
    let local = Settings {
        compaction: ClientCompaction::Local(1_800),
        ..settings.clone()
    };
    let decoded_local = Settings::decode(local.encode()).unwrap();
    assert_eq!(decoded_local.compaction, ClientCompaction::Local(1_800));
    assert!(Client::new(decoded_local).requires_local_compaction());
    assert_eq!(
        decoded
            .api
            .clone()
            .anthropic_client_for(decoded.model)
            .model,
        "tenant/sonnet"
    );
    assert_eq!(
        decoded.api.key_helper.as_deref().unwrap().encode(),
        settings.api.key_helper.as_deref().unwrap().encode(),
    );
    let api = frame["api"].as_object_mut().unwrap();
    api.remove("extra_body");
    api.remove("betas");
    api.remove("custom_headers");
    api.remove("auth_token");
    api.remove("model_behaviors");
    api.remove("model_overrides");
    api.remove("max_output_tokens");
    api.remove("api_key_helper");
    let legacy = Settings::decode(frame).unwrap();
    assert!(legacy.api.extra_body.is_empty());
    assert!(legacy.api.betas.is_empty());
    assert!(legacy.api.custom_headers.is_empty());
    assert!(legacy.api.auth_token.is_empty());
    let mut legacy_configuration = json!({});
    legacy
        .api
        .write_model_configuration(&mut legacy_configuration);
    assert_eq!(legacy_configuration["model_behaviors"], json!({}));
    assert_eq!(legacy_configuration["model_overrides"], json!({}));
    assert!(legacy.api.key_helper.is_none());
}

#[test]
fn a_live_worker_keeps_the_helper_cache_only_for_the_same_gateway() {
    let mut api = Api::new(String::new(), "https://old.example.test".into());
    let helper = Arc::new(ApiKeyHelper::new(
        "printf worker-fixture".into(),
        std::path::Path::new("/tmp"),
        1000,
    ));
    api.key_helper = Some(helper.clone());
    let mut overrides = RequestOverrides {
        gateway: Some(api.gateway_snapshot()),
        ..RequestOverrides::default()
    };

    let mut frame = json!({"gateway": api.gateway_snapshot().encode()});
    overrides.update(&mut frame).unwrap();
    api.apply_gateway(overrides.gateway.clone().unwrap());
    assert!(Arc::ptr_eq(api.key_helper.as_ref().unwrap(), &helper));

    frame["gateway"]["base"] = json!("https://new.example.test");
    frame["gateway"]["custom_headers"] = json!("X-Tenant: new-fixture");
    overrides.update(&mut frame).unwrap();
    api.apply_gateway(overrides.gateway.unwrap());
    assert_eq!(api.base, "https://new.example.test");
    assert_eq!(api.custom_headers, "X-Tenant: new-fixture");
    let updated = api.key_helper.as_ref().unwrap();
    assert!(!Arc::ptr_eq(updated, &helper));
    assert_eq!(updated.encode(), helper.encode());
}

#[tokio::test]
async fn the_worker_replies_to_multiple_calls_and_preserves_deltas_and_retry_details() {
    let tool = |name: &str| ToolSpec {
        name: name.into(),
        description: String::new(),
        input_schema: json!({"type":"object"}),
    };
    let messages = [user_message()];
    let tools = [tool("ToolSearch")];
    let deferred = [tool("mcp__fixture__lookup")];
    let catalog = ToolSearchCatalog {
        search_name: "ToolSearch",
        definitions: &deferred,
    };
    let request = Request {
        system: "Use the fixture tools.",
        tools: &tools,
        messages: &messages,
    };
    let mut bytes = Vec::new();
    let mut history = History::default();
    let mut count = Call::encode(Action::Count, &request, Some(catalog), &mut history);
    count["betas"] = json!(["fixture-count-2026-01-01"]);
    let effort = Arc::new(RwLock::new(Some("xhigh".into())));
    let advisor = Arc::new(RwLock::new(Some("claude-opus-4-8".into())));
    let mut api = Api::new("fixture".into(), "invalid fixture endpoint".into());
    let active_effort = effort.clone();
    api.turn_effort = Some(Arc::new(move |_, _| active_effort.read().unwrap().clone()));
    let active_advisor = advisor.clone();
    api.advisor_reader = Some(Arc::new(move |pending| {
        pending
            .map(str::to_owned)
            .or_else(|| active_advisor.read().unwrap().clone())
    }));
    let caller = Client::new(Settings {
        backend: Backend::Anthropic,
        api,
        model: "claude-sonnet-5-5".into(),
        effort: "medium".into(),
        compaction: ClientCompaction::Off,
        thinking: ThinkingConfig::default(),
        cache_ttl: CacheTtl::default(),
    });
    let mut live = caller.encode_request(Action::Send, &request, Some(catalog), &mut history, None);
    assert_eq!(caller.request_effort().as_deref(), Some("xhigh"));
    assert_eq!(live["advisor_model"], "claude-opus-4-8");
    assert_eq!(live["advisor_generation"], 0);
    live["extra_body"] = json!({"inference_geo":"us"});
    live["betas"] = json!(["fixture-send-2026-01-01"]);
    *effort.write().unwrap() = None;
    *advisor.write().unwrap() = None;
    caller.settings.api.advisor_availability.reset_pairing();
    assert_eq!(caller.request_effort().as_deref(), Some("medium"));
    let mut cleared = caller.encode_request(Action::Send, &request, None, &mut history, None);
    assert_eq!(cleared.get("advisor_model"), Some(&Value::Null));
    assert_eq!(cleared["advisor_generation"], 1);
    let messages = [
        user_message(),
        Message {
            role: Role::Assistant,
            blocks: vec![Block::AdvisorCall {
                raw: json!({"type":"server_tool_use","id":"srvtoolu_pending","name":"advisor","input":{}}),
                model: "claude-opus-5-5".into(),
            }],
        },
    ];
    let pending = caller.encode_request(
        Action::Send,
        &Request {
            messages: &messages,
            ..request
        },
        None,
        &mut History::default(),
        None,
    );
    assert_eq!(pending["advisor_model"], "claude-opus-5-5");
    cleared["extra_body"] = json!({});
    cleared["betas"] = json!([]);
    for call in [count, live, cleared] {
        write_frame(&mut bytes, &call).unwrap();
    }
    let mut output = Vec::new();
    let overrides = RwLock::new(RequestOverrides::default());
    serve(&mut Cursor::new(bytes), &Fixture, &overrides, |reply| {
        let active = overrides.read().unwrap();
        match &reply {
            Reply::Count(_) => assert_eq!(active.betas, ["fixture-count-2026-01-01"]),
            Reply::Response(_, _) => {
                assert_eq!(active.extra_body["inference_geo"], "us");
                assert_eq!(active.betas, ["fixture-send-2026-01-01"]);
                assert_eq!(active.turn_effort.read().unwrap().as_deref(), Some("xhigh"));
                assert_eq!(active.advisor_model.as_deref(), Some("claude-opus-4-8"));
                assert_eq!(active.advisor_availability.pairing_state(), (0, false));
            }
            Reply::Error(_) => {
                assert!(active.extra_body.is_empty());
                assert!(active.betas.is_empty());
                assert!(active.turn_effort.read().unwrap().is_none());
                assert!(active.advisor_model.is_none());
                assert_eq!(active.advisor_availability.pairing_state(), (1, false));
            }
            _ => {}
        }
        write_frame(&mut output, &reply.encode())
    })
    .await
    .unwrap();
    let mut output = Cursor::new(output);
    assert!(matches!(
        next_reply(&mut output),
        Some(Reply::Count(Some(22)))
    ));
    for expected in ["Look", "up"] {
        assert!(matches!(next_reply(&mut output), Some(Reply::Text(text)) if text == expected));
    }
    let Some(Reply::Response(response, usage)) = next_reply(&mut output) else {
        panic!("expected model response");
    };
    assert!(
        matches!(&response.blocks[..], [Block::Opaque { provider: Provider::Anthropic, raw }, Block::ToolCall { name, .. }] if raw["signature"] == "fixture" && name == "mcp__fixture__lookup")
    );
    assert_eq!(response.stop, StopReason::ToolUse);
    assert_eq!(response.cached_input_tokens, Some(3));
    assert_eq!(usage.output_tokens, Some(5));
    assert_eq!(usage.inference_geo, Some(InferenceGeo::Us));
    assert_eq!(
        usage.advisor_usage.as_ref(),
        [AdvisorUsage {
            model: "claude-opus-5-5".into(),
            input_tokens: 11,
            output_tokens: 7,
            cache_read_input_tokens: 2,
            cache_write_input_tokens: 8,
            one_hour_cache_write_input_tokens: Some(8),
        }]
    );
    let Some(Reply::Error(error)) = next_reply(&mut output) else {
        panic!("expected model error");
    };
    assert!(matches!(&error, ModelError::Http { status: 429, body, .. } if body == "retry later"));
    assert_eq!(error.retry_after(), Some(Duration::from_secs(3)));
    assert!(next_reply(&mut output).is_none());
}

#[test]
fn request_history_reuses_only_the_exact_prefix_and_reseeds_a_new_worker() {
    let signed = |zero| Message {
        role: Role::Assistant,
        blocks: vec![Block::Opaque {
            provider: Provider::Anthropic,
            raw: json!({"type":"thinking","signature":"fixture","value":zero}),
        }],
    };
    let mut parent = History::default();
    let mut child = History::default();
    let mut messages = vec![user_message(), signed(-0.0)];
    child.receive(parent.prepare(&messages)).unwrap();
    messages.push(Message {
        role: Role::User,
        blocks: vec![Block::Text("Next message".into())],
    });
    let delta = parent.prepare(&messages);
    assert_eq!(
        delta,
        json!({"base":2,"keep":2,"messages":[encode_message(&messages[2])]})
    );
    child.receive(delta.clone()).unwrap();
    assert_eq!(child.messages(), messages);
    assert!(child.receive(delta).is_err());
    assert_eq!(child.messages(), messages);
    assert_eq!(
        parent.prepare(&messages),
        json!({"base":3,"keep":3,"messages":[]})
    );

    let projection = vec![user_message(), signed(0.0)];
    let projected = parent.prepare(&projection);
    assert_eq!(
        projected,
        json!({"base":3,"keep":1,"messages":[encode_message(&projection[1])]})
    );
    child.receive(projected).unwrap();
    assert_eq!(
        encode_message(&child.messages()[1]).to_string(),
        encode_message(&projection[1]).to_string()
    );
    assert_eq!(child.messages().len(), 2);

    let mut restarted = History::default();
    restarted
        .receive(History::default().prepare(&projection))
        .unwrap();
    assert_eq!(restarted.messages(), projection);
}

#[test]
fn a_streamed_tool_call_crosses_the_worker_pipe() {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &Reply::ToolCall("bash".into()).encode()).unwrap();
    assert!(matches!(
        next_reply(&mut Cursor::new(bytes)),
        Some(Reply::ToolCall(name)) if name == "bash"
    ));
}

#[test]
fn the_worker_rejects_an_oversize_or_truncated_frame() {
    let mut large = Cursor::new((MAX_CHUNK as u32 + 1).to_be_bytes());
    assert!(
        matches!(read_frame(&mut large), Err(error) if error.kind() == io::ErrorKind::InvalidData)
    );
    let mut short = Cursor::new([0, 0, 0, 2, b'{']);
    assert!(
        matches!(read_frame(&mut short), Err(error) if error.kind() == io::ErrorKind::UnexpectedEof)
    );
    let mut incomplete = Cursor::new([0x80, 0, 0, 2, b'{', b'}']);
    assert!(
        matches!(read_frame(&mut incomplete), Err(error) if error.kind() == io::ErrorKind::UnexpectedEof)
    );
}

#[tokio::test]
async fn async_and_blocking_pipe_ends_preserve_chunked_frames_and_the_next_message() {
    let history = json!({"history": "長".repeat(MAX_CHUNK)});
    let wake = json!({"wake": true});
    let mut wire = Vec::new();
    write_async_frame(&mut wire, &history).await.unwrap();
    write_async_frame(&mut wire, &wake).await.unwrap();
    let mut bytes = wire.as_slice();
    assert_eq!(read_frame(&mut bytes).unwrap(), Some(history.clone()));
    assert_eq!(read_frame(&mut bytes).unwrap(), Some(wake.clone()));
    assert_eq!(read_frame(&mut bytes).unwrap(), None);

    wire.clear();
    write_frame(&mut wire, &history).unwrap();
    write_frame(&mut wire, &wake).unwrap();
    let mut bytes = wire.as_slice();
    assert_eq!(read_async_frame(&mut bytes).await.unwrap(), history);
    assert_eq!(read_async_frame(&mut bytes).await.unwrap(), wake);
    assert!(bytes.is_empty());
}
