use super::*;

#[tokio::test]
async fn claude_google_cloud_sends_native_messages_counts_and_model_probes() {
    struct Fixture;

    impl ApiKeySource for Fixture {
        fn key(&self, rejected: Option<Arc<str>>) -> ApiKeyFuture<'_> {
            assert!(rejected.is_none());
            Box::pin(async { Ok("google-token-fixture".into()) })
        }
    }

    let base = "https://claude.googleapis.com/v1/projects/fixture/locations/global/workspaces/wrkspc_fixture/invoke";
    let gateway = CloudGateway::new(
        base,
        CloudGatewayProtocol::ClaudeGoogleCloud {
            project: Some("fixture".into()),
            workspace: Some("wrkspc_fixture".into()),
            location: "global".into(),
            custom_base: false,
            skip_auth: false,
        },
    )
    .unwrap();
    let mut client = AnthropicClient::new(String::new(), base.into())
        .with_cloud_gateway(Some(gateway))
        .with_api_key_source(Some(Arc::new(Fixture)))
        .with_custom_headers(
            "Anthropic-Workspace-Id: wrkspc_other\nX-Api-Key: unused-fixture".into(),
        );
    client.model = "claude-sonnet-5-5".into();
    let input = Request {
        system: "fixture",
        messages: &[],
        tools: &[],
    };
    let generate = client.request_overrides(true).await.unwrap();
    let inspect = client.request_overrides(false).await.unwrap();
    for (builder, suffix) in [
        (
            client.model_request(&input, "", None, false, &generate).0,
            "",
        ),
        (
            client
                .model_request(&input, "/count_tokens", None, false, &inspect)
                .0,
            "/count_tokens",
        ),
        (client.model_confirmation_request(&inspect), "?beta=true"),
    ] {
        let request = builder.build().unwrap();
        assert_eq!(
            request.url().as_str(),
            format!("{base}/v1/messages{suffix}")
        );
        let headers = request.headers();
        assert_eq!(headers["authorization"], "Bearer google-token-fixture");
        assert!(headers["authorization"].is_sensitive());
        assert!(!headers.contains_key("x-api-key"));
        assert!(!headers.contains_key("anthropic-workspace-id"));
        assert_eq!(headers["anthropic-version"], API_VERSION);
        let body: Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body["model"], "claude-sonnet-5-5");
        assert!(body.get("anthropic_version").is_none());
    }
    let client = client.with_custom_headers("Authorization: Bearer explicit-fixture".into());
    let overrides = client.request_overrides(true).await.unwrap();
    assert!(overrides.helper_key.is_none());
    assert_eq!(
        overrides.headers.values[AUTHORIZATION],
        "Bearer explicit-fixture"
    );
}

#[tokio::test]
async fn claude_aws_keeps_the_workspace_and_authentication_on_native_requests() {
    for (key, token) in [("workspace-key-fixture", ""), ("", "proxy-token-fixture")] {
        let gateway = CloudGateway::new(
            "https://aws-proxy.example.test/custom/",
            CloudGatewayProtocol::ClaudeAws {
                workspace: "wrkspc_fixture".into(),
                region: "us-east-1".into(),
                custom_base: true,
                skip_auth: key.is_empty(),
            },
        )
        .unwrap();
        let mut client = AnthropicClient::new(key.into(), gateway.base_url().to_string())
            .with_cloud_gateway(Some(gateway))
            .with_auth_token(token.into())
            .with_custom_headers("Anthropic-Workspace-Id: wrkspc_other\nX-Fixture: value".into());
        client.model = "claude-sonnet-4-6".into();
        let input = Request {
            system: "fixture",
            messages: &[],
            tools: &[],
        };
        let generate = client.request_overrides(true).await.unwrap();
        let inspect = client.request_overrides(false).await.unwrap();
        for (builder, path) in [
            (
                client.model_request(&input, "", None, false, &generate).0,
                "v1/messages",
            ),
            (
                client
                    .model_request(&input, "/count_tokens", None, false, &inspect)
                    .0,
                "v1/messages/count_tokens",
            ),
            (
                client.model_confirmation_request(&inspect),
                "v1/messages?beta=true",
            ),
        ] {
            let request = builder.build().unwrap();
            assert_eq!(
                request.url().as_str(),
                format!("https://aws-proxy.example.test/custom/{path}")
            );
            let headers = request.headers();
            assert_eq!(headers["anthropic-workspace-id"], "wrkspc_fixture");
            assert_eq!(headers["anthropic-version"], API_VERSION);
            assert_eq!(headers["x-fixture"], "value");
            if key.is_empty() {
                assert_eq!(headers["authorization"], format!("Bearer {token}"));
                assert!(!headers.contains_key("x-api-key"));
            } else {
                assert_eq!(headers["x-api-key"], key);
                assert!(headers["x-api-key"].is_sensitive());
                assert!(!headers.contains_key("authorization"));
            }
            let body: Value =
                serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
            assert_eq!(body["model"], "claude-sonnet-4-6");
        }
    }
}

#[tokio::test]
async fn mantle_and_invoke_select_the_endpoint_format_and_headers_for_each_model() {
    let region = BedrockRegion {
        name: "us-east-1".into(),
        source: BedrockRegionSource::Environment,
    };
    let gateway = CloudGateway::new(
        &bedrock_endpoint(&region.name),
        CloudGatewayProtocol::Bedrock,
    )
    .unwrap()
    .with_bedrock_region(region)
    .with_bedrock_service_tier("priority".into())
    .unwrap()
    .with_mantle_alongside_invoke()
    .unwrap();
    let mut client = AnthropicClient::new(String::new(), gateway.base_url().to_string())
        .with_cloud_gateway(Some(gateway))
        .with_auth_token("fixture-bedrock-key".into());
    let request = Request {
        system: "fixture",
        tools: &[],
        messages: &[],
    };
    for (model, native, path) in [
        ("anthropic.claude-opus-4-8", true, "/anthropic/v1/messages"),
        (
            "us.anthropic.claude-opus-5-5",
            false,
            "/model/us.anthropic.claude-opus-5-5/invoke-with-response-stream",
        ),
        (
            "anthropic.claude-haiku-4-5-20251001-v1:0",
            false,
            "/model/anthropic.claude-haiku-4-5-20251001-v1:0/invoke-with-response-stream",
        ),
    ] {
        client.model = model.into();
        let overrides = client.request_overrides(true).await.unwrap();
        let generation = client
            .model_request(&request, "", None, false, &overrides)
            .0
            .build()
            .unwrap();
        let invoke = client
            .request("", &json!({"model":model, "stream":false}), "", &overrides)
            .build()
            .unwrap();
        let non_generation = client.request_overrides(false).await.unwrap();
        let count = client
            .model_request(&request, "/count_tokens", None, false, &non_generation)
            .0
            .build()
            .unwrap();
        let confirmation = client
            .model_confirmation_request(&non_generation)
            .build()
            .unwrap();
        assert_eq!(generation.url().path(), path);
        assert!(!count.headers().contains_key(BEDROCK_SERVICE_TIER_HEADER));
        assert!(
            !confirmation
                .headers()
                .contains_key(BEDROCK_SERVICE_TIER_HEADER)
        );
        let body: Value =
            serde_json::from_slice(generation.body().unwrap().as_bytes().unwrap()).unwrap();
        if native {
            assert_eq!(
                generation.url().host_str(),
                Some("bedrock-mantle.us-east-1.api.aws")
            );
            assert_eq!(count.url().path(), "/anthropic/v1/messages/count_tokens");
            assert_eq!(generation.headers()["anthropic-version"], "2023-06-01");
            assert_eq!(generation.headers()["x-api-key"], "fixture-bedrock-key");
            assert!(generation.headers()["x-api-key"].is_sensitive());
            assert!(!generation.headers().contains_key("authorization"));
            assert_eq!(body["stream"], true);
            assert_eq!(body["model"], model);
            assert!(body["anthropic_version"].is_null());
            assert!(
                !generation
                    .headers()
                    .contains_key(BEDROCK_SERVICE_TIER_HEADER)
            );
            assert!(!invoke.headers().contains_key(BEDROCK_SERVICE_TIER_HEADER));
        } else {
            assert_eq!(
                generation.url().host_str(),
                Some("bedrock-runtime.us-east-1.amazonaws.com")
            );
            assert!(count.url().path().ends_with("/count-tokens"));
            assert_eq!(
                generation.headers()["authorization"],
                "Bearer fixture-bedrock-key"
            );
            assert!(!generation.headers().contains_key("x-api-key"));
            assert_eq!(body["anthropic_version"], "bedrock-2023-05-31");
            assert!(body["model"].is_null());
            assert_eq!(
                generation.headers()[BEDROCK_SERVICE_TIER_HEADER],
                "priority"
            );
            assert_eq!(invoke.headers()[BEDROCK_SERVICE_TIER_HEADER], "priority");
        }
    }
}

#[tokio::test]
async fn bedrock_service_tier_validates_only_the_header_used_for_inference() {
    let base = "https://fixture.invalid/bedrock/";
    let gateway = CloudGateway::new(base, CloudGatewayProtocol::Bedrock)
        .unwrap()
        .with_bedrock_service_tier("invalid\r\nprivate-fixture".into())
        .unwrap();
    let client = AnthropicClient::new(String::new(), base.into()).with_cloud_gateway(Some(gateway));
    let error = client
        .request_overrides(true)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("ANTHROPIC_BEDROCK_SERVICE_TIER"), "{error}");
    assert!(!error.contains("private-fixture"));
    let confirmation = client.request_overrides(false).await.unwrap();
    assert!(
        !confirmation
            .headers
            .values
            .contains_key(BEDROCK_SERVICE_TIER_HEADER)
    );

    let custom = client
        .with_custom_headers("X-Amzn-Bedrock-Service-Tier: flex".into())
        .request_overrides(true)
        .await
        .unwrap();
    assert_eq!(custom.headers.values[BEDROCK_SERVICE_TIER_HEADER], "flex");
}

#[tokio::test]
async fn mantle_preserves_the_gateway_prefix_and_explicit_model_mappings() {
    let base = "https://fixture.invalid/gateway/";
    let mut client = AnthropicClient::new(String::new(), base.into())
        .with_cloud_gateway(Some(
            CloudGateway::new(base, CloudGatewayProtocol::Mantle).unwrap(),
        ))
        .with_custom_headers("Authorization: Bearer gateway-fixture".into());
    for (model, explicit, expected) in [
        ("claude-opus-5-5", false, "anthropic.claude-opus-5-5"),
        ("claude-opus-5-5", true, "claude-opus-5-5"),
        ("claude-unsupported", false, "claude-unsupported"),
    ] {
        client.model = model.into();
        client.provider_model_override = explicit;
        let overrides = client.request_overrides(false).await.unwrap();
        let request = client
            .model_confirmation_request(&overrides)
            .build()
            .unwrap();
        assert_eq!(
            request.url().as_str(),
            "https://fixture.invalid/gateway/v1/messages?beta=true"
        );
        assert_eq!(request.headers()["authorization"], "Bearer gateway-fixture");
        assert!(!request.headers().contains_key("x-api-key"));
        let body: Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body["model"], expected);
    }
}

#[tokio::test]
async fn foundry_authenticates_messages_probes_and_token_counts() {
    let base = "https://fixture.services.ai.azure.com/anthropic/";
    let inputs = Request {
        system: "fixture",
        tools: &[],
        messages: &[],
    };
    for (api_key, token, header, expected) in [
        ("key-fixture", "", "x-api-key", "key-fixture"),
        ("", "token-fixture", "authorization", "Bearer token-fixture"),
    ] {
        let mut client = AnthropicClient::new(api_key.into(), base.into())
            .with_auth_token(token.into())
            .with_cloud_gateway(Some(
                CloudGateway::new(base, CloudGatewayProtocol::Foundry { resource: None }).unwrap(),
            ));
        client.model = "team-deployment[1m]".into();
        let overrides = client.request_overrides(true).await.unwrap();
        for (builder, path, query, stream) in [
            (
                client.model_request(&inputs, "", None, false, &overrides).0,
                "/anthropic/v1/messages",
                None,
                true,
            ),
            (
                client
                    .model_request(&inputs, "/count_tokens", None, false, &overrides)
                    .0,
                "/anthropic/v1/messages/count_tokens",
                None,
                false,
            ),
            (
                client.model_confirmation_request(&overrides),
                "/anthropic/v1/messages",
                Some("beta=true"),
                false,
            ),
        ] {
            let wire = builder.build().unwrap();
            assert_eq!(wire.url().path(), path);
            assert_eq!(wire.url().query(), query);
            assert_eq!(wire.headers()["anthropic-version"], "2023-06-01");
            assert_eq!(wire.headers()[header], expected);
            assert!(wire.headers()[header].is_sensitive());
            let absent = if token.is_empty() {
                "authorization"
            } else {
                "x-api-key"
            };
            assert!(!wire.headers().contains_key(absent));
            let body: Value =
                serde_json::from_slice(wire.body().unwrap().as_bytes().unwrap()).unwrap();
            assert_eq!(body["model"], "team-deployment");
            assert_eq!(body["stream"] == true, stream);
        }
    }
}

#[tokio::test]
async fn bedrock_small_model_uses_its_region_for_generation_probes_and_token_counts() {
    let base = bedrock_endpoint("us-east-1");
    let small = "arn:aws-cn:bedrock:cn-north-1:000000000000:application-inference-profile/small";
    let gateway = CloudGateway::new(&base, CloudGatewayProtocol::Bedrock)
        .unwrap()
        .with_bedrock_region(BedrockRegion {
            name: "us-east-1".into(),
            source: BedrockRegionSource::Environment,
        })
        .with_bedrock_small_model_region(small.into(), "cn-north-1".into())
        .unwrap();
    let mut client = AnthropicClient::new(String::new(), base)
        .with_cloud_gateway(Some(gateway))
        .with_auth_token("fixture-gateway-token".into());
    let request = Request {
        system: "fixture",
        tools: &[],
        messages: &[],
    };
    for (model, host) in [
        (small, "bedrock-runtime.cn-north-1.amazonaws.com.cn"),
        (
            "us.anthropic.claude-opus-5-5",
            "bedrock-runtime.us-east-1.amazonaws.com",
        ),
    ] {
        client.model = model.into();
        let overrides = client.request_overrides(true).await.unwrap();
        let (generation, _) = client.model_request(&request, "", None, false, &overrides);
        let (count, _) = client.model_request(&request, "/count_tokens", None, false, &overrides);
        for (builder, operation) in [
            (generation, "/invoke-with-response-stream"),
            (count, "/count-tokens"),
            (client.model_confirmation_request(&overrides), "/invoke"),
        ] {
            let wire = builder.build().unwrap();
            assert_eq!(wire.url().host_str(), Some(host));
            assert!(wire.url().path().ends_with(operation));
            assert_eq!(
                wire.headers()["authorization"],
                "Bearer fixture-gateway-token"
            );
        }
    }
}

#[tokio::test]
async fn cloud_gateways_translate_messages_confirmation_and_token_count() {
    let request = Request {
        system: "fixture",
        tools: &[],
        messages: &[],
    };
    let model = "arn:aws:bedrock:us-east-1:000000000000:application-inference-profile/fixture";
    let base = "https://cloud-gateway.example.test/prefix";
    let mut bedrock = AnthropicClient::new("unrelated-api-key".into(), base.into())
        .with_cloud_gateway(Some(
            CloudGateway::new(base, CloudGatewayProtocol::Bedrock).unwrap(),
        ))
        .with_auth_token("fixture-gateway-token".into())
        .with_betas(vec!["fixture-beta".into()], None);
    bedrock.model = model.into();
    let overrides = bedrock.request_overrides(true).await.unwrap();
    let (generation, _) = bedrock.model_request(&request, "", None, false, &overrides);
    let generation = generation.build().unwrap();
    assert_eq!(
        generation.url().path(),
        "/prefix/model/arn:aws:bedrock:us-east-1:000000000000:application-inference-profile%2Ffixture/invoke-with-response-stream"
    );
    assert_eq!(
        generation.headers()["x-amzn-bedrock-accept"],
        "application/json"
    );
    assert_eq!(
        generation.headers()["authorization"],
        "Bearer fixture-gateway-token"
    );
    assert!(generation.headers()["authorization"].is_sensitive());
    assert!(!generation.headers().contains_key("x-api-key"));
    assert!(!generation.headers().contains_key("anthropic-beta"));
    let wire_body = |request: &reqwest::Request| -> Value {
        serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap()
    };
    let body = wire_body(&generation);
    assert!(body["model"].is_null() && body["stream"].is_null());
    assert_eq!(body["anthropic_version"], "bedrock-2023-05-31");
    assert_eq!(body["anthropic_beta"], json!(["fixture-beta"]));
    let (count, _) = bedrock.model_request(&request, "/count_tokens", None, false, &overrides);
    let count = count.build().unwrap();
    assert!(count.url().path().ends_with("/count-tokens"));
    assert_eq!(
        wire_body(&count)["input"]["invokeModel"]["body"],
        noa_code_core::encode_base64(
            br#"{"anthropic_beta":["fixture-beta"],"anthropic_version":"bedrock-2023-05-31","max_tokens":1,"messages":[],"system":"fixture","thinking":{"type":"adaptive"},"tools":[]}"#
        )
    );
    let confirm = bedrock
        .model_confirmation_request(&overrides)
        .build()
        .unwrap();
    assert!(confirm.url().path().ends_with("/invoke"));
    assert_eq!(confirm.url().query(), None);

    let base = "https://cloud-gateway.example.test/vertex/v1";
    let mut vertex = AnthropicClient::new(String::new(), base.into()).with_cloud_gateway(Some(
        CloudGateway::new(
            base,
            CloudGatewayProtocol::Vertex {
                project: "fixture-project".into(),
                region: "global".into(),
            },
        )
        .unwrap(),
    ));
    vertex.model = "claude-sonnet-4-5@20250929".into();
    let overrides = vertex.request_overrides(true).await.unwrap();
    let (generation, _) = vertex.model_request(&request, "", None, false, &overrides);
    let generation = generation.build().unwrap();
    let root = "/vertex/v1/projects/fixture-project/locations/global/publishers/anthropic/models";
    assert_eq!(
        generation.url().path(),
        format!("{root}/claude-sonnet-4-5@20250929:streamRawPredict")
    );
    let body = wire_body(&generation);
    assert_eq!(body["stream"], true);
    assert_eq!(body["anthropic_version"], "vertex-2023-10-16");
    assert!(body["model"].is_null());
    let (count, _) = vertex.model_request(&request, "/count_tokens", None, false, &overrides);
    let count = count.build().unwrap();
    assert_eq!(
        count.url().path(),
        format!("{root}/count-tokens:rawPredict")
    );
    assert_eq!(wire_body(&count)["model"], vertex.model);
    let confirm = vertex
        .model_confirmation_request(&overrides)
        .build()
        .unwrap();
    assert_eq!(
        confirm.url().path(),
        format!("{root}/claude-sonnet-4-5@20250929:rawPredict")
    );
}
