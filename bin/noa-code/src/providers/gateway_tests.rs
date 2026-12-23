use std::sync::Arc;

use noa_code_agent::InstructionSources;
use noa_code_anthropic::{ApiKeySource, CacheTtl};
use noa_code_core::ModelError;
use serde_json::{Value, json};

use super::gateway::resolve_anthropic_gateway;
use super::network::DISABLE_PROXY_SCHEME_REPAIR;
use super::*;
use crate::settings::{GatewaySettings, Settings};

#[test]
fn a_plain_proxy_host_stops_terminal_starts_and_every_start_when_repair_is_off() {
    let lookup = |pairs: &'static [(&'static str, &'static str)]| {
        move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    };
    let plain = lookup(&[("HTTPS_PROXY", "proxy.example:8080")]);
    let error = proxy_scheme_error(plain, true).unwrap();
    assert!(
        error.starts_with("HTTPS_PROXY is set to a plain host:port"),
        "{error}"
    );
    assert!(error.ends_with("http://proxy.example:8080"), "{error}");
    assert_eq!(proxy_scheme_error(plain, false), None);
    let strict = lookup(&[
        ("https_proxy", "proxy.example:8080"),
        (DISABLE_PROXY_SCHEME_REPAIR, "1"),
    ]);
    assert!(
        proxy_scheme_error(strict, false)
            .unwrap()
            .starts_with("https_proxy")
    );
    let full = lookup(&[("HTTPS_PROXY", "http://proxy.example:8080")]);
    assert_eq!(proxy_scheme_error(full, true), None);
    assert_eq!(proxy_scheme_error(lookup(&[]), true), None);
}

#[test]
fn cloud_gateway_settings_round_trip_through_worker_frames() {
    let setting = |environment: Value| {
        let mut settings = GatewaySettings::default();
        settings.merge(json!({"env":environment}).as_object().unwrap(), false, true);
        settings
    };
    let old = setting(json!({
        "CLAUDE_CODE_USE_VERTEX": "true",
        "CLAUDE_CODE_SKIP_VERTEX_AUTH": "1",
        "ANTHROPIC_VERTEX_BASE_URL": "https://vertex.example.test/v1",
        "ANTHROPIC_VERTEX_PROJECT_ID": "fixture-project",
        "CLOUD_ML_REGION": "global",
        "ANTHROPIC_CUSTOM_HEADERS": "Authorization: Bearer fixture-gateway",
        "ANTHROPIC_API_KEY": "unrelated-fixture-key",
        "ANTHROPIC_AUTH_TOKEN": "unrelated-fixture-token",
    }));
    let snapshot = resolve_anthropic_gateway(&old, None, true).unwrap();
    assert_eq!(
        snapshot.custom_headers,
        "Authorization: Bearer fixture-gateway"
    );
    assert!(snapshot.key.is_empty() && snapshot.auth_token.is_empty());
    let frame = snapshot.encode();
    assert_eq!(frame["cloud"]["project"], "fixture-project");
    let restored = GatewaySnapshot::decode(&frame, None).unwrap();
    assert_eq!(restored.cloud_gateway, snapshot.cloud_gateway);
    let mut edited = setting(json!({
        "ANTHROPIC_VERTEX_BASE_URL": "https://other.example.test/v1"
    }));
    edited.inherit_environment(&old);
    assert_eq!(edited.value("CLAUDE_CODE_USE_VERTEX"), Some("true"));
    assert_eq!(edited.value("ANTHROPIC_CUSTOM_HEADERS"), None);
    assert_eq!(edited.value("CLAUDE_CODE_SKIP_VERTEX_AUTH"), None);

    let bedrock = setting(json!({
        "CLAUDE_CODE_USE_BEDROCK": "1",
        "CLAUDE_CODE_SKIP_BEDROCK_AUTH": "1",
        "ANTHROPIC_BEDROCK_BASE_URL": "https://bedrock.example.test",
        "ANTHROPIC_BEDROCK_REGION_PREFIX": "eu",
        "AWS_REGION": "us-east-1"
    }));
    let snapshot = resolve_anthropic_gateway(&bedrock, None, false).unwrap();
    assert_eq!(
        cloud_gateway_default_model(&bedrock, "opus").as_deref(),
        Some("eu.anthropic.claude-opus-5-5")
    );
    assert_eq!(snapshot.encode()["cloud"]["provider"], "bedrock");
}

#[test]
fn output_budget_applies_to_generation_and_honors_the_models_cap() {
    let mut api = Api::new("fixture".into(), "https://fixture.example.test".into());
    let request = noa_code_core::Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    for (model, configured, expected) in [
        ("claude-sonnet-4-6", 5_000, 5_000),
        ("claude-3-5-sonnet-20241022", 200_000, 8_192),
        ("claude-sonnet-4-5-20250929", 200_000, 64_000),
        ("tenant/unknown", 200_000, 128_000),
    ] {
        api.max_output_tokens = Some(configured);
        let client = api.clone().anthropic_client_for(model.into());
        assert_eq!(client.body(&request)["max_tokens"], expected);
    }
}

#[test]
fn request_model_overrides_preserve_the_selected_versions_capabilities() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let layer = json!({
        "env": {
            "ANTHROPIC_API_KEY": "noa-gateway-fixture",
            "ANTHROPIC_BASE_URL": "https://fixture.example.test"
        },
        "modelOverrides": {
            "claude-opus-4-7": "tenant/opus",
            "claude-sonnet-4-5-20250929": "tenant/sonnet",
            "claude-opus-4-99": "unknown-fixture"
        },
        "availableModels": ["claude-opus-4-7", "claude-sonnet-4-5"]
    });
    let settings = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::ALL,
        Some(("{}".into(), layer.as_object().unwrap().clone())),
        &cwd.join("managed"),
    )
    .unwrap();
    let api = Backend::Anthropic.api_for(Some(&settings)).unwrap();
    let body = |model: &str| {
        api.clone()
            .anthropic_client_for(model.into())
            .body(&noa_code_core::Request {
                system: "",
                tools: &[],
                messages: &[],
            })
    };
    let opus = body("claude-opus-4-7");
    assert_eq!(opus["model"], "tenant/opus");
    assert_eq!(opus["thinking"]["type"], "adaptive");
    assert_eq!(opus["output_config"]["effort"], "high");
    assert_eq!(body("claude-opus-4-7[1m]"), opus);
    assert_eq!(body("tenant/opus"), opus);
    let sonnet = body("claude-sonnet-4-5-20250929");
    assert_eq!(sonnet["model"], "tenant/sonnet");
    assert_eq!(sonnet["thinking"]["type"], "enabled");
    assert!(sonnet.get("output_config").is_none());
    assert_eq!(body("claude-sonnet-4-5")["model"], "claude-sonnet-4-5");
    assert_eq!(body("claude-opus-4-99")["model"], "claude-opus-4-99");
    assert!(settings.allows_model("tenant/opus"));
    assert!(settings.allows_model("tenant/sonnet"));
    assert!(!settings.allows_model("unknown-fixture"));
}

#[test]
fn legacy_opus_ids_remap_to_current_opus_only_on_the_anthropic_api() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let load = |env: Value| {
        let layer = json!({ "env": env });
        Settings::load_with_managed(
            cwd,
            None,
            InstructionSources::ALL,
            Some(("{}".into(), layer.as_object().unwrap().clone())),
            &cwd.join("managed"),
        )
        .unwrap()
    };
    let direct = load(json!({}));
    let current = crate::settings::model_id("opus".into());
    assert_eq!(direct.main_model_id("claude-opus-4-1"), current);
    assert_eq!(direct.main_model_id("claude-opus-4-20250514"), current);
    assert_eq!(direct.main_model_id("claude-opus-4-1[1m]"), current);
    assert_eq!(direct.main_model_id("claude-opus-4-6"), "claude-opus-4-6");
    let kept = load(json!({"CLAUDE_CODE_DISABLE_LEGACY_MODEL_REMAP": "1"}));
    assert_eq!(kept.main_model_id("claude-opus-4-1"), "claude-opus-4-1");
    let bedrock = load(json!({
        "CLAUDE_CODE_USE_BEDROCK": "1",
        "AWS_REGION": "us-east-1",
        "AWS_BEARER_TOKEN_BEDROCK": "bedrock-fixture"
    }));
    assert_eq!(bedrock.main_model_id("claude-opus-4-1"), "claude-opus-4-1");
}

#[test]
fn per_model_prompt_caching_switches_disable_only_their_family() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let layer = json!({
        "env": {
            "ANTHROPIC_API_KEY": "noa-gateway-fixture",
            "ANTHROPIC_BASE_URL": "https://fixture.example.test",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL": "tenant-small",
            "DISABLE_PROMPT_CACHING_HAIKU": "1",
            "DISABLE_PROMPT_CACHING_FABLE": "1"
        }
    });
    let settings = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::ALL,
        Some(("{}".into(), layer.as_object().unwrap().clone())),
        &cwd.join("managed"),
    )
    .unwrap();
    let api = Backend::Anthropic.api_for(Some(&settings)).unwrap();
    let cached = |api: &Api, model: &str| {
        api.clone()
            .anthropic_client_for(model.into())
            .with_cache_ttl(CacheTtl::OneHour)
            .body(&noa_code_core::Request {
                system: "rules",
                tools: &[],
                messages: &[],
            })["system"][0]
            .get("cache_control")
            .is_some()
    };
    assert!(!cached(&api, "tenant-small"));
    assert!(!cached(&api, "claude-haiku-4-5"));
    assert!(!cached(&api, "claude-fable-5-2"));
    assert!(cached(&api, "claude-sonnet-4-6"));
    assert!(cached(&api, "claude-opus-4-7"));

    let mut frame = json!({});
    api.write_model_configuration(&mut frame);
    assert!(frame["uncached_models"].is_array());
    let mut worker = Api::new(String::new(), "https://fixture.example.test".into());
    worker.read_model_configuration(&frame).unwrap();
    assert!(!cached(&worker, "tenant-small"));
    assert!(cached(&worker, "claude-sonnet-4-6"));
}

#[test]
fn global_prompt_caching_disable_survives_worker_frames_and_ttl_overrides() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let layer = json!({"env":{
        "ANTHROPIC_API_KEY":"noa-gateway-fixture",
        "ANTHROPIC_BASE_URL":"https://fixture.example.test",
        "DISABLE_PROMPT_CACHING":"1",
        "DISABLE_PROMPT_CACHING_HAIKU":"1",
        "FORCE_PROMPT_CACHING_5M":"1",
        "ENABLE_PROMPT_CACHING_1H":"1"
    }});
    let settings = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::ALL,
        Some(("{}".into(), layer.as_object().unwrap().clone())),
        &cwd.join("managed"),
    )
    .unwrap();
    assert!(settings.prompt_cache_ttl() == CacheTtl::Disabled);
    let api = Backend::Anthropic.api_for(Some(&settings)).unwrap();
    let mut frame = json!({});
    api.write_model_configuration(&mut frame);
    assert_eq!(frame["uncached_models"]["all"], true);
    let mut worker = Api::new(String::new(), "https://fixture.example.test".into());
    worker.read_model_configuration(&frame).unwrap();
    for api in [api, worker] {
        for model in ["claude-haiku-5-5", "claude-sonnet-4-6", "tenant-model"] {
            let body = api
                .clone()
                .anthropic_client_for(model.into())
                .with_cache_ttl(CacheTtl::OneHour)
                .with_prompt_cache(noa_code_core::PromptCache::Conversation)
                .body(&noa_code_core::Request {
                    system: "rules",
                    tools: &[],
                    messages: &[],
                });
            assert_eq!(body["system"], "rules");
            assert!(body.get("cache_control").is_none());
        }
    }
}

#[test]
fn gateway_worker_frames_preserve_the_key_source_and_accept_older_frames() {
    let mut gateway = Api::new(String::new(), "http://127.0.0.1:9".into()).gateway_snapshot();
    gateway.key_source = SdkKeySource::Helper;
    let mut frame = gateway.encode();
    let restored = GatewaySnapshot::decode(&frame, None).unwrap();
    assert_eq!(restored.key_source.name(), "apiKeyHelper");
    frame.as_object_mut().unwrap().remove("key_source");
    frame["key"] = json!("worker-fixture-value");
    let legacy = GatewaySnapshot::decode(&frame, None).unwrap();
    assert_eq!(legacy.key_source.name(), "ANTHROPIC_API_KEY");
}

#[tokio::test]
async fn gateway_reload_pairs_the_endpoint_and_credentials_from_the_new_settings() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    std::fs::create_dir(cwd.join(".claude")).unwrap();
    let file = cwd.join(".claude/settings.json");
    let write = |layer: Value| std::fs::write(&file, layer.to_string()).unwrap();
    write(json!({"env": {
        "ANTHROPIC_BASE_URL": "https://old.example.test",
        "ANTHROPIC_AUTH_TOKEN": "old-token-fixture",
        "ANTHROPIC_API_KEY": "",
        "ANTHROPIC_CUSTOM_HEADERS": "X-Tenant: old-tenant-fixture"
    }}));
    let mut settings = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::ALL,
        None,
        &cwd.join("managed"),
    )
    .unwrap();
    settings.trusted_workspace_gateway = true;
    let api = Backend::Anthropic.api_for(Some(&settings)).unwrap();
    let model_access = api.model_availability_source();
    let read = api.gateway_reader.unwrap();
    let original = read().unwrap();
    assert_eq!(original.base, "https://old.example.test");
    assert_eq!(original.auth_token, "old-token-fixture");
    let rejected = ModelError::Http {
        status: 400,
        body: json!({"error": {
            "type": "invalid_request_error",
            "message": "In order to access this model, your organization or workspace must have data retention enabled."
        }})
        .to_string(),
        retry_after: None,
    };
    let fable = "claude-fable-5-2";
    original
        .model_availability
        .record_response(fable, Err(&rejected));

    std::fs::write(&file, "{").unwrap();
    assert_eq!(read().unwrap().encode(), original.encode());
    assert!(model_access().unwrap().unavailable(fable).is_some());

    write(json!({
        "env": {
            "ANTHROPIC_BASE_URL": "https://new.example.test",
            "ANTHROPIC_API_KEY": "",
            "CLAUDE_CODE_API_KEY_HELPER_TTL_MS": "60000"
        },
        "apiKeyHelper": "printf x >> helper-runs; printf helper-fixture"
    }));
    let changed = read().unwrap();
    assert_eq!(changed.base, "https://new.example.test");
    assert!(changed.auth_token.is_empty());
    assert!(changed.custom_headers.is_empty());
    assert!(model_access().unwrap().unavailable(fable).is_none());
    original
        .model_availability
        .record_response(fable, Err(&rejected));
    assert!(model_access().unwrap().unavailable(fable).is_none());
    let helper = changed.helper.unwrap();
    assert_eq!(&*helper.key(None).await.unwrap(), "helper-fixture");
    assert!(Arc::ptr_eq(&helper, &read().unwrap().helper.unwrap()));

    write(json!({
        "env": {"ANTHROPIC_API_KEY": "", "ANTHROPIC_AUTH_TOKEN": "new-token-fixture"}
    }));
    let replacement = read().unwrap();
    assert_eq!(replacement.base, "https://new.example.test");
    assert_eq!(replacement.auth_token, "new-token-fixture");
    assert!(replacement.helper.is_none());
    assert_eq!(std::fs::read(cwd.join("helper-runs")).unwrap(), b"x");
}
