use super::*;

#[test]
fn model_cache_warns_only_before_expiry_and_when_switching_models() {
    use noa_code_anthropic::CacheTtl;

    let cache = ModelCache::default();
    cache.record("claude-sonnet-5-5");
    assert!(!cache.loses_warm_prefix("claude-sonnet-5-5", CacheTtl::OneHour));
    assert!(cache.loses_warm_prefix("claude-opus-5-5", CacheTtl::OneHour));
    assert!(!cache.loses_warm_prefix("claude-opus-5-5", CacheTtl::Disabled));
    cache.0.write().unwrap().as_mut().unwrap().1 = Instant::now() - Duration::from_secs(3601);
    assert!(!cache.loses_warm_prefix("claude-opus-5-5", CacheTtl::OneHour));
}

#[test]
fn sdk_thinking_overrides_are_atomic_and_reset_the_launch_budget() {
    let settings = Settings::default();
    let controls = Controls::new(&settings, None, None, None).with_thinking(
        Some(LaunchThinking::Enabled),
        Some(4_096),
        Some(LaunchThinkingDisplay::Summarized),
    );
    let launch = controls.thinking();
    assert_eq!(launch.mode, ThinkingMode::Enabled);
    assert_eq!(launch.budget, Some(4_096));
    assert!(
        controls
            .select_sdk_thinking(&json!({
                "max_thinking_tokens":0, "thinking_display":"invalid"
            }))
            .is_err()
    );
    assert_eq!(controls.thinking(), launch);
    assert!(
        controls
            .select_sdk_thinking(&json!({"max_thinking_tokens":0}))
            .unwrap()
    );
    assert_eq!(controls.thinking().mode, ThinkingMode::Disabled);
    assert!(
        controls
            .select_sdk_thinking(&json!({"thinking_display":"omitted"}))
            .unwrap()
    );
    assert_eq!(controls.thinking().mode, ThinkingMode::Disabled);
    assert!(
        controls
            .select_sdk_thinking(&json!({"max_thinking_tokens":null}))
            .unwrap()
    );
    assert_eq!(controls.thinking().budget, Some(4_096));
    assert_eq!(controls.thinking().mode, ThinkingMode::Enabled);
    assert_eq!(controls.thinking().display, Some(ThinkingDisplay::Omitted));
    assert!(
        controls
            .select_sdk_thinking(&json!({"thinking_display":null}))
            .unwrap()
    );
    assert_eq!(controls.thinking().display, None);
    assert!(!controls.select_sdk_thinking(&json!({})).unwrap());
}

#[test]
fn session_clients_carry_the_refusal_fallback_for_each_flag_category() {
    let root = noa_code_tools::tempdir().unwrap();
    let chain = |launch: Value| {
        let settings = Settings::load(
            root.path(),
            None,
            InstructionSources::ALL,
            Some(("--settings".into(), launch.as_object().unwrap().clone())),
        )
        .unwrap();
        let controls = Controls::new(&settings, None, None, None);
        let api = Api::new("fixture".into(), "http://127.0.0.1:9".into());
        let config = SessionConfig {
            cwd: root.path().into(),
            provider: "anthropic".into(),
            model: "claude-opus-5-5".into(),
            effort: "high".into(),
            permissions: "default".into(),
            compaction: false,
            system: String::new(),
            agent: None,
        };
        controls
            .clients(Backend::Anthropic, &api, &config)
            .1
            .map(|chain| {
                chain
                    .refusal
                    .iter()
                    .map(|fallback| {
                        format!(
                            "{}:{}:{}",
                            fallback.from, fallback.category, fallback.fallback.model
                        )
                    })
                    .collect::<Vec<_>>()
            })
    };
    assert_eq!(
        chain(json!({})).unwrap(),
        [
            "claude-opus-5-5:bio:claude-opus-5",
            "claude-opus-5-5:cyber:claude-opus-4-8"
        ]
    );
    assert!(chain(json!({"env": {"CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK": "1"}})).is_none());
}

#[test]
fn haiku_alias_changes_clients_with_plan_mode_and_explicit_model_ids_stay_fixed() {
    let root = noa_code_tools::tempdir().unwrap();
    let launch = json!({
        "availableModels": ["haiku", "claude-sonnet-4-6"],
        "env": {
            "ANTHROPIC_DEFAULT_HAIKU_MODEL": "claude-haiku-5-5",
            "ANTHROPIC_DEFAULT_SONNET_MODEL": "claude-sonnet-5-5"
        }
    });
    let settings = Settings::load(
        root.path(),
        None,
        InstructionSources::ALL,
        Some(("--settings".into(), launch.as_object().unwrap().clone())),
    )
    .unwrap();
    let controls = Controls::new(&settings, None, None, None);
    let api = Api::new("fixture".into(), "http://127.0.0.1:9".into());
    let mut config = SessionConfig {
        cwd: root.path().into(),
        provider: "anthropic".into(),
        model: settings.session_model_id("haiku"),
        effort: "medium".into(),
        permissions: "default".into(),
        compaction: false,
        system: String::new(),
        agent: None,
    };
    assert_eq!(config.model, "haiku");
    assert!(settings.same_haiku_selection("haiku", "claude-haiku-5-5"));
    let (client, _) = controls.clients(Backend::Anthropic, &api, &config);
    assert_eq!(client.selected_for_request().unwrap().0, "claude-haiku-5-5");
    settings
        .permissions
        .set_mode(Some(ClaudePermissionMode::Plan))
        .unwrap();
    assert_eq!(
        client.selected_for_request().unwrap().0,
        "claude-sonnet-4-6"
    );
    config.model = "claude-haiku-5-5".into();
    let (explicit, _) = controls.clients(Backend::Anthropic, &api, &config);
    assert_eq!(
        explicit.selected_for_request().unwrap().0,
        "claude-haiku-5-5"
    );
    settings
        .permissions
        .set_mode(Some(ClaudePermissionMode::Manual))
        .unwrap();
    assert_eq!(client.selected_for_request().unwrap().0, "claude-haiku-5-5");
    assert_eq!(
        explicit.selected_for_request().unwrap().0,
        "claude-haiku-5-5"
    );
}
