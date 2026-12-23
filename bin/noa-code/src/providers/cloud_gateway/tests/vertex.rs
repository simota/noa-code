use super::*;

#[test]
fn a_configured_service_account_key_file_reaches_the_adc_command() {
    assert_eq!(
        google_adc_command(&settings(serde_json::json!({}))),
        GOOGLE_ADC_COMMAND
    );
    assert_eq!(
        google_adc_command(&settings(serde_json::json!({
            "GOOGLE_APPLICATION_CREDENTIALS": "/keys/it's.json"
        }))),
        format!(
            "export GOOGLE_APPLICATION_CREDENTIALS='/keys/it'\\''s.json'; {GOOGLE_ADC_COMMAND}"
        )
    );
}

#[test]
fn vertex_model_region_from_project_settings_requires_gateway_trust() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let root = fixture.path();
    let profile = root.join("profile");
    let project = root.join(".claude");
    for directory in [&profile, &project] {
        std::fs::create_dir(directory).unwrap();
    }
    let model_region = "VERTEX_REGION_CLAUDE_4_6_SONNET";
    std::fs::write(
        profile.join("settings.json"),
        json!({"env":{model_region:"us-east5"}}).to_string(),
    )
    .unwrap();
    let project_file = project.join("settings.json");
    std::fs::write(
        &project_file,
        json!({"env":{model_region:"europe-west1"}}).to_string(),
    )
    .unwrap();
    let mut loaded = crate::settings::Settings::load_with_managed(
        root,
        Some(&profile),
        noa_code_agent::InstructionSources::ALL,
        None,
        &root.join("managed"),
    )
    .unwrap();
    let region = |settings: &crate::settings::Settings| {
        settings
            .gateway_settings()
            .value(model_region)
            .map(str::to_owned)
    };
    loaded.trusted_workspace_gateway = false;
    assert_eq!(region(&loaded).as_deref(), Some("us-east5"));
    loaded.trusted_workspace_gateway = true;
    assert_eq!(region(&loaded).as_deref(), Some("europe-west1"));
    std::fs::write(&project_file, "{}").unwrap();
    let reload = loaded.gateway_settings_source().unwrap();
    assert_eq!(reload().unwrap().value(model_region), Some("us-east5"));
}

#[test]
fn vertex_model_regions_survive_worker_handoff_and_follow_settings_reload() {
    let mut environment = json!({
        "CLAUDE_CODE_USE_BEDROCK": "0",
        "CLAUDE_CODE_USE_VERTEX": "1",
        "CLAUDE_CODE_SKIP_VERTEX_AUTH": "0",
        "ANTHROPIC_VERTEX_PROJECT_ID": "fixture-project",
        "ANTHROPIC_VERTEX_BASE_URL": "",
        "CLOUD_ML_REGION": "global",
        "VERTEX_REGION_CLAUDE_4_6_SONNET": "europe-west1",
        "VERTEX_REGION_CLAUDE_HAIKU_4_5": "invalid/region"
    });
    let resolve =
        |config: &GatewaySettings| resolve_anthropic_gateway(config, None, false).unwrap();
    let initial = settings(environment.clone());
    let frame = resolve(&initial).encode();
    assert_eq!(
        frame["cloud"]["model_regions"]["claude-sonnet-4-6"],
        "europe-west1"
    );
    assert!(frame["cloud"]["model_regions"]["claude-haiku-4-5"].is_null());
    assert_eq!(frame["cloud"]["regional_endpoints"], true);
    let restored = GatewaySnapshot::decode(&frame, None).unwrap();
    assert_eq!(restored.encode(), frame);

    let mut gateway_environment = environment.clone();
    gateway_environment["CLAUDE_CODE_SKIP_VERTEX_AUTH"] = json!("1");
    gateway_environment["ANTHROPIC_VERTEX_BASE_URL"] =
        json!("https://gateway.example.test/vertex/v1");
    let gateway_frame = resolve(&settings(gateway_environment)).encode();
    assert_eq!(gateway_frame["cloud"]["regional_endpoints"], false);
    assert_eq!(
        gateway_frame["cloud"]["model_regions"]["claude-sonnet-4-6"],
        "europe-west1"
    );

    environment
        .as_object_mut()
        .unwrap()
        .remove("VERTEX_REGION_CLAUDE_4_6_SONNET");
    let mut reloaded = settings(environment);
    reloaded.inherit_environment(&initial);
    assert_eq!(reloaded.value("VERTEX_REGION_CLAUDE_4_6_SONNET"), None);
}

#[test]
fn vertex_quota_project_keeps_the_model_project_and_respects_custom_headers() {
    let mut environment = json!({
        "CLAUDE_CODE_USE_BEDROCK": "0",
        "CLAUDE_CODE_USE_VERTEX": "1",
        "CLAUDE_CODE_SKIP_VERTEX_AUTH": "0",
        "ANTHROPIC_VERTEX_PROJECT_ID": "model-project-fixture",
        "ANTHROPIC_VERTEX_BASE_URL": "",
        "ANTHROPIC_CUSTOM_HEADERS": "X-Fixture: preserve",
        "GOOGLE_CLOUD_QUOTA_PROJECT": "realm.example:billing-project-fixture",
    });
    let resolve = |environment| resolve_anthropic_gateway(&settings(environment), None, false);
    let snapshot = resolve(environment.clone()).unwrap();
    assert_eq!(
        snapshot.encode()["cloud"]["project"],
        "model-project-fixture"
    );
    assert_eq!(
        snapshot.custom_headers,
        "X-Fixture: preserve\nX-Goog-User-Project: realm.example:billing-project-fixture"
    );
    environment["ANTHROPIC_CUSTOM_HEADERS"] =
        json!("x-Google-fixture: preserve\nx-goog-user-project: override-fixture");
    let snapshot = resolve(environment.clone()).unwrap();
    assert_eq!(
        snapshot.custom_headers,
        environment["ANTHROPIC_CUSTOM_HEADERS"].as_str().unwrap()
    );
    environment["ANTHROPIC_CUSTOM_HEADERS"] = json!("");
    environment["GOOGLE_CLOUD_QUOTA_PROJECT"] = json!("fixture\nAuthorization: cannot-escape");
    assert_eq!(
        resolve(environment).err().as_deref(),
        Some("Invalid GOOGLE_CLOUD_QUOTA_PROJECT")
    );
}

#[test]
fn vertex_adc_chooses_the_native_regional_endpoint_and_survives_a_worker_handoff() {
    for (region, base) in [
        ("global", "https://aiplatform.googleapis.com/v1"),
        ("us", "https://aiplatform.us.rep.googleapis.com/v1"),
        ("eu", "https://aiplatform.eu.rep.googleapis.com/v1"),
        (
            "europe-west1",
            "https://europe-west1-aiplatform.googleapis.com/v1",
        ),
        (
            "invalid/region",
            "https://us-east5-aiplatform.googleapis.com/v1",
        ),
    ] {
        let config = settings(json!({
            "CLAUDE_CODE_USE_BEDROCK": "0",
            "CLAUDE_CODE_USE_VERTEX": "1",
            "CLAUDE_CODE_SKIP_VERTEX_AUTH": "0",
            "ANTHROPIC_VERTEX_PROJECT_ID": "fixture-project",
            "ANTHROPIC_VERTEX_BASE_URL": "",
            "CLOUD_ML_REGION": region
        }));
        let snapshot = resolve_anthropic_gateway(&config, None, false).unwrap();
        assert_eq!(snapshot.base, base);
        assert!(snapshot.auth_token.is_empty());
        let frame = snapshot.encode();
        assert_eq!(frame["api_key_helper"]["command"], GOOGLE_ADC_COMMAND);
        let restored = GatewaySnapshot::decode(&frame, None).unwrap();
        assert_eq!(restored.encode(), frame);
    }
}
