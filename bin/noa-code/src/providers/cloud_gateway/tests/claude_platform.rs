use super::*;

#[test]
fn claude_google_cloud_maps_native_and_delegated_routes_across_worker_handoff() {
    for (base, skip, expected) in [
        (
            "",
            "0",
            "https://claude.googleapis.com/v1/projects/fallback-project/locations/global/workspaces/wrkspc_fixture/invoke",
        ),
        (
            "https://proxy.invalid/gcp",
            "1",
            "https://proxy.invalid/gcp",
        ),
    ] {
        let config = settings(json!({
            "CLAUDE_CODE_USE_BEDROCK": "0",
            "CLAUDE_CODE_USE_MANTLE": "1",
            "CLAUDE_CODE_USE_VERTEX": "1",
            "CLAUDE_CODE_USE_FOUNDRY": "0",
            "CLAUDE_CODE_USE_ANTHROPIC_AWS": "0",
            "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD": "1",
            "ANTHROPIC_GOOGLE_CLOUD_PROJECT": "",
            "ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID": "wrkspc_fixture",
            "ANTHROPIC_GOOGLE_CLOUD_LOCATION": "",
            "ANTHROPIC_GOOGLE_CLOUD_BASE_URL": base,
            "CLAUDE_CODE_SKIP_ANTHROPIC_GOOGLE_CLOUD_AUTH": skip,
            "GOOGLE_CLOUD_PROJECT": "fallback-project",
            "ANTHROPIC_API_KEY": "ordinary-key-fixture",
            "ANTHROPIC_AUTH_TOKEN": "ordinary-token-fixture",
        }));
        assert_eq!(
            cloud_gateway_default_model(&config, "sonnet").as_deref(),
            Some("claude-sonnet-5-5")
        );
        let snapshot = resolve_anthropic_gateway(&config, None, true).unwrap();
        let frame = snapshot.encode();
        let restored = GatewaySnapshot::decode(&frame, None).unwrap();
        assert_eq!(restored.base, expected);
        assert_eq!(restored.cloud_gateway, snapshot.cloud_gateway);
        assert!(restored.key.is_empty());
        assert!(restored.auth_token.is_empty());
        if skip == "1" {
            assert!(restored.helper.is_none());
        } else {
            assert!(restored.helper.is_some());
            assert_eq!(frame["api_key_helper"]["command"], GOOGLE_ADC_COMMAND);
        }
    }
}

#[test]
fn claude_google_cloud_requires_workspace_coordinates_only_on_the_native_route() {
    let native = settings(json!({
        "ANTHROPIC_GOOGLE_CLOUD_BASE_URL": "",
        "ANTHROPIC_GOOGLE_CLOUD_PROJECT": "fixture-project",
        "ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID": "",
    }));
    assert!(
        claude_google_cloud_destination(&native)
            .unwrap_err()
            .contains(CLAUDE_GOOGLE_CLOUD_WORKSPACE)
    );
    let proxy = settings(json!({
        "ANTHROPIC_GOOGLE_CLOUD_BASE_URL": "https://proxy.invalid/gcp/",
        "ANTHROPIC_GOOGLE_CLOUD_PROJECT": "",
        "GOOGLE_CLOUD_PROJECT": "",
        "ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID": "",
        "ANTHROPIC_GOOGLE_CLOUD_LOCATION": "",
    }));
    assert_eq!(
        claude_google_cloud_destination(&proxy).unwrap().0,
        "https://proxy.invalid/gcp/"
    );
    assert!(claude_google_cloud_endpoint("fixture-project", "global", "../other").is_err());

    let routed = settings(json!({
        "ANTHROPIC_GOOGLE_CLOUD_BASE_URL": "",
        "ANTHROPIC_GOOGLE_CLOUD_PROJECT": "selected-project",
        "GOOGLE_CLOUD_PROJECT": "fallback-project",
        "ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID": "wrkspc_fixture",
        "ANTHROPIC_GOOGLE_CLOUD_LOCATION": "us-east1",
    }));
    assert_eq!(
        claude_google_cloud_destination(&routed).unwrap().0,
        "https://claude.googleapis.com/v1/projects/selected-project/locations/us-east1/workspaces/wrkspc_fixture/invoke"
    );
}

#[test]
fn claude_aws_resolves_credentials_and_workspace_across_worker_handoff() {
    for (endpoint, skip, expected_key, expected_token) in [
        ("", "0", "workspace-key-fixture", ""),
        (
            "https://proxy.invalid/service",
            "1",
            "",
            "proxy-token-fixture",
        ),
    ] {
        let config = settings(json!({
            "CLAUDE_CODE_USE_BEDROCK": "0",
            "CLAUDE_CODE_USE_MANTLE": "0",
            "CLAUDE_CODE_USE_VERTEX": "0",
            "CLAUDE_CODE_USE_FOUNDRY": "0",
            "CLAUDE_CODE_USE_ANTHROPIC_AWS": "1",
            "ANTHROPIC_AWS_WORKSPACE_ID": "wrkspc_fixture",
            "ANTHROPIC_AWS_BASE_URL": endpoint,
            "ANTHROPIC_AWS_API_KEY": "workspace-key-fixture",
            "CLAUDE_CODE_SKIP_ANTHROPIC_AWS_AUTH": skip,
            "ANTHROPIC_AUTH_TOKEN": "proxy-token-fixture",
            "ANTHROPIC_API_KEY": "ordinary-key-fixture",
            "AWS_REGION": "us-west-2",
        }));
        let source = resolve_anthropic_gateway(&config, None, false).unwrap();
        let restored = GatewaySnapshot::decode(&source.encode(), None).unwrap();
        assert_eq!(restored.cloud_gateway, source.cloud_gateway);
        assert_eq!(restored.key, expected_key);
        assert_eq!(restored.auth_token, expected_token);
        assert_eq!(
            restored.base,
            if endpoint.is_empty() {
                "https://aws-external-anthropic.us-west-2.api.aws"
            } else {
                endpoint
            }
        );
        assert_eq!(
            cloud_gateway_default_model(&config, "sonnet").as_deref(),
            Some("claude-sonnet-4-6")
        );
        let report = CloudStatus::from_gateway(
            restored.cloud_gateway.as_ref().unwrap(),
            "claude-sonnet-4-6",
            false,
        )
        .report();
        assert!(report.contains("Claude Platform on AWS"));
        assert!(report.contains("wrkspc_fixture"));
        assert!(report.contains("us-west-2"));
        assert!(!report.contains("workspace-key-fixture"));
        assert!(!report.contains("proxy-token-fixture"));
    }
}

#[test]
fn claude_aws_does_not_carry_configured_keys_to_a_different_workspace() {
    let previous = settings(json!({
        "CLAUDE_CODE_USE_BEDROCK": "0",
        "CLAUDE_CODE_USE_MANTLE": "0",
        "CLAUDE_CODE_USE_VERTEX": "0",
        "CLAUDE_CODE_USE_FOUNDRY": "0",
        "CLAUDE_CODE_USE_ANTHROPIC_AWS": "1",
        "ANTHROPIC_AWS_WORKSPACE_ID": "wrkspc_original",
        "ANTHROPIC_AWS_BASE_URL": "https://proxy.invalid/service",
        "ANTHROPIC_AWS_API_KEY": "key-fixture",
    }));
    let mut current = settings(json!({"ANTHROPIC_AWS_WORKSPACE_ID": "wrkspc_new"}));
    current.inherit_environment(&previous);
    assert_eq!(current.value(CLAUDE_AWS_WORKSPACE), Some("wrkspc_new"));
    assert_eq!(current.value(CLAUDE_AWS_API_KEY), None);
    assert_eq!(
        current.value(CLAUDE_AWS[1]),
        Some("https://proxy.invalid/service")
    );
}
