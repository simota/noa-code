use super::*;

#[test]
fn foundry_routes_and_credentials_survive_worker_handoff() {
    for (base, token, key, skip, auth_header) in [
        ("", "bearer-fixture", "key-fixture", "1", ""),
        ("https://proxy.invalid/azure", "", "key-fixture", "1", ""),
        (
            "https://proxy.invalid/azure",
            "",
            "",
            "1",
            "Authorization: Bearer proxy-fixture",
        ),
        ("", "", "", "0", ""),
    ] {
        let config = settings(json!({
            "CLAUDE_CODE_USE_BEDROCK": "0",
            "CLAUDE_CODE_USE_VERTEX": "0",
            "CLAUDE_CODE_USE_FOUNDRY": "1",
            "ANTHROPIC_FOUNDRY_RESOURCE": "sandbox-azure",
            "ANTHROPIC_FOUNDRY_BASE_URL": base,
            "ANTHROPIC_FOUNDRY_API_KEY": key,
            "ANTHROPIC_FOUNDRY_AUTH_TOKEN": token,
            "CLAUDE_CODE_SKIP_FOUNDRY_AUTH": skip,
            "ANTHROPIC_CUSTOM_HEADERS": auth_header,
            "ANTHROPIC_API_KEY": "unrelated-fixture",
        }));
        let snapshot = resolve_anthropic_gateway(&config, None, false).unwrap();
        let frame = snapshot.encode();
        let restored = GatewaySnapshot::decode(&frame, None).unwrap();
        assert_eq!(
            restored.base,
            if base.is_empty() {
                "https://sandbox-azure.services.ai.azure.com/anthropic"
            } else {
                base
            }
        );
        assert_eq!(restored.key, if token.is_empty() { key } else { "" });
        assert_eq!(restored.auth_token, token);
        assert_eq!(restored.custom_headers, auth_header);
        assert_eq!(restored.cloud_gateway, snapshot.cloud_gateway);
        assert_eq!(
            restored.helper.is_some(),
            token.is_empty() && key.is_empty() && skip == "0",
        );
        if let Some(helper) = restored.helper {
            assert_eq!(helper.encode()["kind"], "foundry_entra");
        }
    }
}

#[test]
fn foundry_rejects_urls_in_resource_names_and_does_not_carry_keys_across_resources() {
    for resource in [
        "https://example.invalid",
        "something.azure.com",
        "a@host",
        "-prefix",
        "a/route",
    ] {
        let config = settings(json!({
            "ANTHROPIC_FOUNDRY_RESOURCE": resource,
            "ANTHROPIC_FOUNDRY_BASE_URL": "",
            "ANTHROPIC_FOUNDRY_API_KEY": "fixture",
        }));
        let error = CloudProvider::Foundry.gateway(&config).err().unwrap();
        assert!(error.contains(FOUNDRY_RESOURCE), "{error}");
        assert!(!error.contains("fixture"), "{error}");
    }
    let old = settings(json!({
        "CLAUDE_CODE_USE_BEDROCK": "0",
        "CLAUDE_CODE_USE_VERTEX": "0",
        "CLAUDE_CODE_USE_FOUNDRY": "1",
        "ANTHROPIC_FOUNDRY_RESOURCE": "old-resource",
        "ANTHROPIC_FOUNDRY_BASE_URL": "",
        "ANTHROPIC_FOUNDRY_API_KEY": "previous-key-fixture",
    }));
    let mut next = settings(json!({
        "ANTHROPIC_FOUNDRY_RESOURCE": "new-resource",
    }));
    next.inherit_environment(&old);
    assert_eq!(next.value(FOUNDRY_API_KEY), None);
    assert_eq!(
        CloudProvider::Foundry.destination(&next).as_deref(),
        Some("https://new-resource.services.ai.azure.com/anthropic")
    );
}
