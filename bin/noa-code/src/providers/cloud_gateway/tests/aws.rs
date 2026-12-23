use super::*;

#[test]
fn aws_profiles_list_config_and_credentials_sections_once() {
    let directory = noa_code_tools::tempdir().unwrap();
    let config = directory.path().join("config");
    let credentials = directory.path().join("credentials");
    std::fs::write(
        &config,
        "[default]\nregion = us-west-2\n[profile dev]\n[sso-session corp]\n[services s]\n",
    )
    .unwrap();
    std::fs::write(&credentials, "[ci]\n[dev]\n").unwrap();
    let profiles = aws_profiles(&settings(serde_json::json!({
        "AWS_CONFIG_FILE": config,
        "AWS_SHARED_CREDENTIALS_FILE": credentials,
    })));
    assert_eq!(profiles, ["default", "dev", "ci"]);
}

#[test]
fn mantle_and_invoke_configuration_round_trips_with_worker_defaults_and_region() {
    for (invoke, provider_name, fallback) in [
        ("0", "Amazon Bedrock (Mantle)", "anthropic.claude-haiku-4-5"),
        (
            "1",
            "Amazon Bedrock + Amazon Bedrock (Mantle)",
            "us.anthropic.claude-haiku-4-5-20251001-v1:0",
        ),
    ] {
        let config = settings(json!({
            "CLAUDE_CODE_USE_BEDROCK": invoke,
            "CLAUDE_CODE_USE_MANTLE": "1",
            "CLAUDE_CODE_SKIP_BEDROCK_AUTH": "0",
            "CLAUDE_CODE_SKIP_MANTLE_AUTH": "0",
            "ANTHROPIC_BEDROCK_BASE_URL": "",
            "ANTHROPIC_BEDROCK_MANTLE_BASE_URL": "",
            "ANTHROPIC_BEDROCK_REGION_PREFIX": "us",
            "AWS_REGION": "us-east-1",
            "ANTHROPIC_BEDROCK_SERVICE_TIER": "flex",
            "ANTHROPIC_SMALL_FAST_MODEL_AWS_REGION": "eu-west-1",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL": "anthropic.claude-haiku-4-5",
            "AWS_BEARER_TOKEN_BEDROCK": "fixture-bedrock-key",
        }));
        assert_eq!(
            cloud_gateway_default_model(&config, "haiku").as_deref(),
            Some(fallback)
        );
        let snapshot = resolve_anthropic_gateway(&config, None, false).unwrap();
        let restored = GatewaySnapshot::decode(&snapshot.encode(), None).unwrap();
        let gateway = restored.cloud_gateway.as_ref().unwrap();
        let model = "anthropic.claude-haiku-4-5";
        assert!(gateway.uses_mantle(model));
        assert_eq!(gateway.uses_mantle(fallback), invoke == "0");
        assert_eq!(gateway.mantle_alongside_invoke(), invoke == "1");
        assert_eq!(gateway.bedrock_location(model), Some("eu-west-1"));
        assert_eq!(
            gateway.bedrock_service_tier(),
            (invoke == "1").then_some("flex")
        );
        assert_eq!(restored.auth_token, "fixture-bedrock-key");
        assert_eq!(restored.cloud_gateway, snapshot.cloud_gateway);
        let report = CloudStatus::from_gateway(gateway, model, false).report();
        assert!(report.contains(provider_name), "{report}");
        assert!(report.contains("eu-west-1"), "{report}");
        assert!(!report.contains("fixture-bedrock-key"));
    }
}

#[test]
fn bedrock_service_tier_follows_a_trusted_settings_update_without_carrying_stale_values() {
    let previous = settings(json!({
        "CLAUDE_CODE_USE_BEDROCK": "1",
        "CLAUDE_CODE_SKIP_BEDROCK_AUTH": "0",
        "ANTHROPIC_BEDROCK_BASE_URL": "",
        "AWS_REGION": "us-east-1",
        "AWS_BEARER_TOKEN_BEDROCK": "fixture-bedrock-key",
        "ANTHROPIC_BEDROCK_SERVICE_TIER": "flex",
    }));
    let mut changed = settings(json!({"ANTHROPIC_BEDROCK_SERVICE_TIER":"priority"}));
    changed.inherit_environment(&previous);
    let gateway = CloudProvider::Bedrock.gateway(&changed).unwrap();
    assert_eq!(gateway.transport.bedrock_service_tier(), Some("priority"));
    assert!(changed.value(BEDROCK_API_KEY).is_some());

    let mut removed = GatewaySettings::default();
    removed.inherit_environment(&changed);
    assert_eq!(removed.value(BEDROCK_SERVICE_TIER), None);
    assert!(removed.value(BEDROCK_API_KEY).is_some());
}

#[test]
fn bedrock_api_key_uses_the_native_region_and_preserves_an_explicit_endpoint() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let missing_profile = fixture.path().join("missing-aws-profile");
    for (region, fallback, endpoint, expected) in [
        (
            "eu-west-1",
            "us-west-2",
            "",
            "https://bedrock-runtime.eu-west-1.amazonaws.com",
        ),
        (
            "unsafe.example.test/path",
            "cn-north-1",
            "",
            "https://bedrock-runtime.cn-north-1.amazonaws.com.cn",
        ),
        (
            "us--1",
            "invalid",
            "",
            "https://bedrock-runtime.us-east-1.amazonaws.com",
        ),
        (
            "us-west-2",
            "",
            "https://fixture.example.test/bedrock",
            "https://fixture.example.test/bedrock",
        ),
    ] {
        let config = settings(json!({
            "CLAUDE_CODE_USE_BEDROCK": "1",
            "CLAUDE_CODE_SKIP_BEDROCK_AUTH": "0",
            "AWS_BEARER_TOKEN_BEDROCK": "bedrock-fixture",
            "AWS_REGION": region,
            "AWS_DEFAULT_REGION": fallback,
            "AWS_SHARED_CREDENTIALS_FILE": missing_profile,
            "AWS_CONFIG_FILE": missing_profile,
            "ANTHROPIC_BEDROCK_BASE_URL": endpoint,
            "ANTHROPIC_CUSTOM_HEADERS": "X-Fixture: custom",
            "ANTHROPIC_AUTH_TOKEN": "unrelated-fixture"
        }));
        let snapshot = resolve_anthropic_gateway(&config, None, false).unwrap();
        assert_eq!(snapshot.base, expected);
        assert_eq!(snapshot.auth_token, "bedrock-fixture");
        assert_eq!(snapshot.custom_headers, "X-Fixture: custom");
        assert!(snapshot.key.is_empty());
        let frame = snapshot.encode();
        let restored = GatewaySnapshot::decode(&frame, None).unwrap();
        assert_eq!(restored.auth_token, snapshot.auth_token);
        assert_eq!(restored.cloud_gateway, snapshot.cloud_gateway);
        let transport = restored.cloud_gateway.as_ref().unwrap();
        let region = transport.bedrock_region().unwrap();
        let status = CloudStatus::from_gateway(transport, "fixture-model", false).report();
        assert!(status.contains("API provider  Amazon Bedrock"));
        if fallback == "invalid" {
            assert_eq!(region.name, "us-east-1");
            assert!(status.contains("AWS region  us-east-1 (default)"));
        } else {
            assert_eq!(region.source, BedrockRegionSource::Environment);
            assert!(status.contains(&format!("AWS region  {}", region.name)));
        }
    }
}

#[test]
fn bedrock_profile_regions_select_the_endpoint_and_survive_worker_handoff() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let shared_keys = fixture.path().join("shared-keys.ini");
    let shared_config = fixture.path().join("shared-config.ini");
    std::fs::write(
        &shared_keys,
        "[default]\nregion = us-east-2\n[dev]\nregion = eu-central-1\n",
    )
    .unwrap();
    std::fs::write(
        &shared_config,
        "[profile dev]\nregion = ap-northeast-1 # Tokyo\ns3 =\n  region = eu-west-2\n[sso-session dev]\nregion = us-west-1\n[default]\nregion = cn-north-1\n",
    )
    .unwrap();
    let mut environment = json!({
        "CLAUDE_CODE_USE_BEDROCK": "1",
        "CLAUDE_CODE_SKIP_BEDROCK_AUTH": "0",
        "ANTHROPIC_BEDROCK_BASE_URL": "",
        "AWS_BEARER_TOKEN_BEDROCK": "bedrock-fixture",
        "AWS_REGION": "bad.region",
        "AWS_DEFAULT_REGION": "us-west-2",
        "AWS_PROFILE": "dev",
        "AWS_SHARED_CREDENTIALS_FILE": shared_keys,
        "AWS_CONFIG_FILE": shared_config,
    });
    let check = |environment: &serde_json::Value, region: &str, source, suffix: &str| {
        let config = settings(environment.clone());
        let snapshot = resolve_anthropic_gateway(&config, None, false).unwrap();
        let mut frame = snapshot.encode();
        let domain = if region.starts_with("cn-") {
            "amazonaws.com.cn"
        } else {
            "amazonaws.com"
        };
        assert_eq!(
            frame["base"],
            format!("https://bedrock-runtime.{region}.{domain}")
        );
        let restored = GatewaySnapshot::decode(&frame, None).unwrap();
        let transport = restored.cloud_gateway.as_ref().unwrap();
        assert_eq!(
            transport.bedrock_region(),
            Some(&BedrockRegion {
                name: region.into(),
                source
            })
        );
        let status = CloudStatus::from_gateway(transport, "fixture-model", false).report();
        assert!(status.contains(&format!("AWS region  {region}{suffix}")));
        frame["cloud"]
            .as_object_mut()
            .unwrap()
            .remove("region_source");
        let legacy = GatewaySnapshot::decode(&frame, None).unwrap();
        let legacy = legacy.cloud_gateway.unwrap();
        let legacy_region = legacy.bedrock_region().unwrap();
        assert_eq!(legacy_region.name, region);
        assert_eq!(
            legacy_region.source,
            if source == BedrockRegionSource::Default {
                BedrockRegionSource::Default
            } else {
                BedrockRegionSource::Environment
            }
        );
    };
    check(
        &environment,
        "us-west-2",
        BedrockRegionSource::Environment,
        "",
    );
    environment["AWS_DEFAULT_REGION"] = json!("invalid/region");
    check(
        &environment,
        "eu-central-1",
        BedrockRegionSource::SharedCredentials,
        " (AWS shared credentials file)",
    );
    assert_eq!(
        cloud_gateway_default_model(&settings(environment.clone()), "sonnet")
            .unwrap()
            .split('.')
            .next(),
        Some("eu")
    );
    std::fs::write(&shared_keys, "[dev]\nregion = invalid/region\n").unwrap();
    check(
        &environment,
        "us-east-1",
        BedrockRegionSource::Default,
        " (default)",
    );
    std::fs::write(&shared_keys, "[dev]\noutput = json\n").unwrap();
    check(
        &environment,
        "ap-northeast-1",
        BedrockRegionSource::SharedConfig,
        " (AWS shared config file)",
    );
    environment["AWS_PROFILE"] = json!("");
    check(
        &environment,
        "cn-north-1",
        BedrockRegionSource::SharedConfig,
        " (AWS shared config file)",
    );
    environment["AWS_PROFILE"] = json!("missing");
    check(
        &environment,
        "us-east-1",
        BedrockRegionSource::Default,
        " (default)",
    );
    let previous = settings(environment);
    let mut updated = settings(json!({"AWS_CONFIG_FILE": shared_config}));
    updated.inherit_environment(&previous);
    assert_eq!(updated.value("AWS_PROFILE"), None);
    assert_eq!(updated.value("AWS_SHARED_CREDENTIALS_FILE"), None);
    assert_eq!(updated.value("AWS_REGION"), None);
}

#[test]
fn bedrock_small_model_region_requires_a_pin_and_keeps_custom_gateways() {
    let small = "us.anthropic.claude-haiku-4-5-20251001-v1:0";
    let legacy = "legacy-small-model";
    let mut environment = json!({
        "CLAUDE_CODE_USE_BEDROCK": "1",
        "CLAUDE_CODE_SKIP_BEDROCK_AUTH": "0",
        "ANTHROPIC_BEDROCK_BASE_URL": "",
        "AWS_BEARER_TOKEN_BEDROCK": "bedrock-fixture",
        "AWS_REGION": "us-east-1",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL": small,
        "ANTHROPIC_SMALL_FAST_MODEL": legacy,
        "ANTHROPIC_SMALL_FAST_MODEL_AWS_REGION": "eu-west-2",
    });
    let resolve = |environment: &serde_json::Value| {
        resolve_anthropic_gateway(&settings(environment.clone()), None, false)
            .unwrap()
            .encode()
    };
    let frame = resolve(&environment);
    assert_eq!(
        frame["base"],
        "https://bedrock-runtime.us-east-1.amazonaws.com"
    );
    let restored = GatewaySnapshot::decode(&frame, None).unwrap();
    assert_eq!(restored.encode(), frame);
    let transport = restored.cloud_gateway.unwrap();
    assert_eq!(transport.bedrock_location(small), Some("eu-west-2"));
    assert_eq!(transport.bedrock_location(legacy), Some("us-east-1"));
    assert!(
        CloudStatus::from_gateway(&transport, small, false)
            .report()
            .contains("Effective region  eu-west-2")
    );
    assert!(
        !CloudStatus::from_gateway(&transport, legacy, false)
            .report()
            .contains("Effective region")
    );

    environment["ANTHROPIC_DEFAULT_HAIKU_MODEL"] = json!("");
    assert_eq!(
        resolve(&environment)["cloud"]["small_model_region"]["model"],
        legacy
    );
    environment["ANTHROPIC_SMALL_FAST_MODEL"] = json!("");
    assert!(resolve(&environment)["cloud"]["small_model_region"].is_null());

    environment["ANTHROPIC_DEFAULT_HAIKU_MODEL"] = json!(small);
    environment["ANTHROPIC_SMALL_FAST_MODEL_AWS_REGION"] = json!("invalid/region");
    assert!(resolve(&environment)["cloud"]["small_model_region"].is_null());
    environment["ANTHROPIC_SMALL_FAST_MODEL_AWS_REGION"] = json!("eu-west-2");
    environment["ANTHROPIC_BEDROCK_BASE_URL"] = json!("https://bedrock-gateway.invalid/prefix");
    let custom = resolve(&environment);
    assert_eq!(custom["base"], "https://bedrock-gateway.invalid/prefix");
    assert!(custom["cloud"]["small_model_region"].is_null());
}

#[test]
fn bedrock_without_an_api_key_signs_with_the_aws_default_chain_across_worker_handoff() {
    let mut environment = json!({
        "CLAUDE_CODE_USE_BEDROCK": "1",
        "AWS_REGION": "eu-central-1",
        "AWS_PROFILE": "bedrock-fixture",
        "AWS_ACCESS_KEY_ID": "AKIDSETTINGS",
        "AWS_SECRET_ACCESS_KEY": "settings-secret",
        "CLAUDE_CODE_AWS_CHAIN_RESOLVE_TIMEOUT_MS": "120000",
        "CLAUDE_CODE_SKIP_AWS_CRED_CACHE": "1",
        "AWS_BEARER_TOKEN_BEDROCK": "",
    });
    let mut config = settings(environment.clone());
    config.aws_auth_refresh = Some("aws sso login --profile bedrock-fixture".into());
    config.aws_credential_export = Some("export-fixture".into());
    let connection = CloudProvider::Bedrock.gateway(&config).unwrap();
    assert_eq!(
        connection.base,
        "https://bedrock-runtime.eu-central-1.amazonaws.com"
    );
    let CloudAuthentication::AwsChain(aws) = &connection.auth else {
        panic!("expected AWS default-chain authentication");
    };
    assert_eq!(aws.region, "eu-central-1");
    assert_eq!(
        aws.auth_refresh.as_deref(),
        Some("aws sso login --profile bedrock-fixture")
    );
    assert_eq!(aws.credential_export.as_deref(), Some("export-fixture"));
    for (key, expected) in [
        ("AWS_PROFILE", "bedrock-fixture"),
        ("AWS_ACCESS_KEY_ID", "AKIDSETTINGS"),
        ("AWS_SECRET_ACCESS_KEY", "settings-secret"),
        ("CLAUDE_CODE_AWS_CHAIN_RESOLVE_TIMEOUT_MS", "120000"),
        ("CLAUDE_CODE_SKIP_AWS_CRED_CACHE", "1"),
    ] {
        assert_eq!(
            aws.environment.get(key).map(String::as_str),
            Some(expected),
            "{key}"
        );
    }

    let snapshot = resolve_anthropic_gateway(&config, None, false).unwrap();
    let frame = snapshot.encode();
    assert_eq!(frame["auth_token"], "");
    let restored = GatewaySnapshot::decode(&frame, Some(&snapshot)).unwrap();
    assert!(std::sync::Arc::ptr_eq(
        restored.aws_credentials.as_ref().unwrap(),
        snapshot.aws_credentials.as_ref().unwrap()
    ));
    let fresh = GatewaySnapshot::decode(&frame, None).unwrap();
    assert!(fresh.aws_credentials.unwrap().config() == aws);

    environment["AWS_BEARER_TOKEN_BEDROCK"] = json!("bedrock-fixture");
    let bearer = CloudProvider::Bedrock
        .gateway(&settings(environment.clone()))
        .unwrap();
    assert!(
        matches!(bearer.auth, CloudAuthentication::Bearer(ref token) if token == "bedrock-fixture")
    );
    let bearer_snapshot =
        resolve_anthropic_gateway(&settings(environment.clone()), None, false).unwrap();
    assert!(bearer_snapshot.aws_credentials.is_none());
    assert!(bearer_snapshot.encode()["aws_credentials"].is_null());

    environment["AWS_BEARER_TOKEN_BEDROCK"] = json!("");
    environment["CLAUDE_CODE_USE_MANTLE"] = json!("1");
    let error = CloudProvider::Bedrock
        .gateway(&settings(environment.clone()))
        .err()
        .unwrap();
    assert!(error.contains(BEDROCK_API_KEY), "{error}");
    let error = CloudProvider::Mantle
        .gateway(&settings(environment))
        .err()
        .unwrap();
    assert!(error.contains(BEDROCK_API_KEY), "{error}");
}

#[test]
fn bedrock_api_key_is_withheld_when_the_gateway_handles_authentication() {
    let mut environment = json!({
        "CLAUDE_CODE_SKIP_BEDROCK_AUTH": "1",
        "ANTHROPIC_BEDROCK_BASE_URL": "https://fixture.example.test",
        "AWS_BEARER_TOKEN_BEDROCK": "bedrock-fixture",
        "AWS_REGION": "us-east-1",
    });
    let result = CloudProvider::Bedrock
        .gateway(&settings(environment.clone()))
        .unwrap();
    assert!(matches!(result.auth, CloudAuthentication::Gateway));
    environment["ANTHROPIC_BEDROCK_BASE_URL"] = json!("");
    let error = CloudProvider::Bedrock
        .gateway(&settings(environment.clone()))
        .err()
        .unwrap();
    assert!(error.contains("ANTHROPIC_BEDROCK_BASE_URL is required"));
    environment["CLAUDE_CODE_SKIP_BEDROCK_AUTH"] = json!("0");
    environment["AWS_BEARER_TOKEN_BEDROCK"] = json!("private-fixture\r\ninvalid");
    let error = CloudProvider::Bedrock
        .gateway(&settings(environment))
        .err()
        .unwrap();
    assert!(error.contains(BEDROCK_API_KEY));
    assert!(!error.contains("private-fixture"));
}
