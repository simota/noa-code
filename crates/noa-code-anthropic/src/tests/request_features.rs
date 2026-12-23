use super::*;

#[test]
fn always_enable_effort_sends_effort_for_unrecognized_models_except_known_rejections() {
    let unrecognized = ModelBehavior {
        reference: None,
        supported_capabilities: Some(String::new()),
    };
    let mut client = featured(DEFAULT_BASE_URL, &[]).with_model_behavior(unrecognized.clone());
    client.model = "gateway/custom-deployment".into();
    assert!(client.body(&empty_request()).get("output_config").is_none());
    let mut always = featured(DEFAULT_BASE_URL, &[(ALWAYS_ENABLE_EFFORT, "1")])
        .with_model_behavior(unrecognized);
    always.model = "gateway/custom-deployment".into();
    assert_eq!(
        always.body(&empty_request())["output_config"]["effort"],
        "high"
    );
    for legacy in ["claude-sonnet-4-5", "claude-haiku-4-5", "claude-opus-4-1"] {
        let mut rejected = always.clone().with_model_behavior(ModelBehavior::default());
        rejected.model = legacy.into();
        assert!(
            rejected
                .body(&empty_request())
                .get("output_config")
                .is_none(),
            "{legacy}"
        );
    }
}

#[test]
fn disable_interleaved_thinking_drops_only_the_interleaved_beta() {
    let behavior = ModelBehavior {
        reference: Some("claude-sonnet-4-5".into()),
        supported_capabilities: None,
    };
    let mut client = featured(DEFAULT_BASE_URL, &[]).with_model_behavior(behavior.clone());
    client.model = "gateway/legacy-fixture".into();
    let body = client.body(&empty_request());
    assert!(client.request_betas(&body, true).contains(INTERLEAVED_BETA));
    let mut disabled = featured(DEFAULT_BASE_URL, &[(DISABLE_INTERLEAVED_THINKING, "1")])
        .with_model_behavior(behavior);
    disabled.model = "gateway/legacy-fixture".into();
    let body = disabled.body(&empty_request());
    assert_eq!(body["thinking"]["type"], "enabled");
    let betas = disabled.request_betas(&body, true);
    assert!(!betas.contains(INTERLEAVED_BETA), "{betas}");
    assert!(betas.contains(FALLBACK_BETA));
}

#[test]
fn fine_grained_tool_streaming_follows_the_connection_and_the_switch() {
    let tools = [ToolSpec {
        name: "read".into(),
        description: String::new(),
        input_schema: json!({"type":"object"}),
    }];
    let request = Request {
        system: "",
        tools: &tools,
        messages: &[],
    };
    let eager = |client: &AnthropicClient| {
        client.body(&request)["tools"][0]["eager_input_streaming"] == true
    };
    let gateway = "https://gateway.example.test";
    assert!(eager(&featured(DEFAULT_BASE_URL, &[])));
    assert!(!eager(&featured(gateway, &[])));
    assert!(eager(&featured(
        gateway,
        &[(FINE_GRAINED_TOOL_STREAMING, "1")]
    )));
    assert!(!eager(&featured(
        DEFAULT_BASE_URL,
        &[(FINE_GRAINED_TOOL_STREAMING, "0")]
    )));
    let cloud = |base: &str, protocol| {
        featured(base, &[]).with_cloud_gateway(Some(CloudGateway::new(base, protocol).unwrap()))
    };
    assert!(eager(&cloud(
        "https://bedrock-runtime.us-east-1.amazonaws.com",
        CloudGatewayProtocol::Bedrock
    )));
    assert!(!eager(&cloud(
        "https://bedrock-proxy.example.test",
        CloudGatewayProtocol::Bedrock
    )));
    assert!(!eager(&cloud(
        "https://fixture.services.ai.azure.com/anthropic",
        CloudGatewayProtocol::Foundry { resource: None }
    )));
}

#[test]
fn bedrock_content_type_guard_and_header_less_default() {
    let client = featured(DEFAULT_BASE_URL, &[]);
    assert!(
        client
            .bedrock_event_stream(Some("application/vnd.amazon.eventstream"))
            .unwrap()
    );
    assert!(client.bedrock_event_stream(None).unwrap());
    assert!(client.bedrock_event_stream(Some(" ")).unwrap());
    let rejected = client
        .bedrock_event_stream(Some("text/event-stream; charset=utf-8"))
        .unwrap_err();
    assert!(
        rejected
            .to_string()
            .contains("Bedrock streaming response has content-type text/event-stream"),
        "{rejected}"
    );
    let sse = featured(
        DEFAULT_BASE_URL,
        &[(DISABLE_BEDROCK_CONTENT_TYPE_DEFAULT, "1")],
    );
    assert!(!sse.bedrock_event_stream(None).unwrap());
    assert!(sse.bedrock_event_stream(Some("text/event-stream")).is_err());
    let unguarded = featured(
        DEFAULT_BASE_URL,
        &[(DISABLE_BEDROCK_CONTENT_TYPE_GUARD, "1")],
    );
    assert!(
        !unguarded
            .bedrock_event_stream(Some("text/event-stream"))
            .unwrap()
    );
    assert!(
        unguarded
            .bedrock_event_stream(Some("application/octet-stream"))
            .unwrap()
    );
}
