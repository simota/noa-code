use std::ffi::OsStr;

use noa_code_agent::InstructionSources;
use serde_json::json;

use crate::providers::Backend;
use crate::settings::model_policy::ModelPolicy;
use crate::settings::settings_files::read_override;
use crate::settings::*;

#[test]
fn web_fetch_uses_pinned_haiku_and_falls_back_to_the_current_model_if_disallowed() {
    let dir = noa_code_tools::tempdir().unwrap();
    let cwd = dir.path();
    let managed = cwd.join("managed");
    let load = |allowed| {
        let layer = json!({
            "availableModels": allowed,
            "env": {
                "ANTHROPIC_DEFAULT_HAIKU_MODEL": "bedrock-pinned-haiku",
                "ANTHROPIC_SMALL_FAST_MODEL": "legacy-small-model"
            }
        })
        .to_string();
        Settings::load_with_managed(
            cwd,
            None,
            InstructionSources::ALL,
            Some(read_override(layer.as_ref()).unwrap()),
            &managed,
        )
        .unwrap()
    };
    let sonnet = "claude-sonnet-5-5";
    let opus = "claude-opus-5-5";
    let permits_haiku = load(["bedrock-pinned-haiku", "legacy-small-model"]);
    assert_eq!(
        permits_haiku.web_fetch_model(sonnet).unwrap(),
        "bedrock-pinned-haiku"
    );
    let restricted = load([sonnet, opus]);
    assert_eq!(restricted.web_fetch_model(sonnet).unwrap(), sonnet);
    assert_eq!(restricted.web_fetch_model(opus).unwrap(), opus);
}

#[test]
fn web_fetch_uses_the_vertex_haiku_model_when_no_pin_is_configured() {
    let dir = noa_code_tools::tempdir().unwrap();
    let launch = json!({"env":{
        "CLAUDE_CODE_USE_BEDROCK": "0",
        "CLAUDE_CODE_USE_VERTEX": "1",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL": "",
        "ANTHROPIC_SMALL_FAST_MODEL": ""
    }});
    let settings = Settings::load_with_managed(
        dir.path(),
        None,
        InstructionSources::ALL,
        Some(("--settings".into(), launch.as_object().unwrap().clone())),
        &dir.path().join("managed"),
    )
    .unwrap();
    assert_eq!(
        settings.web_fetch_model("claude-sonnet-5-5").unwrap(),
        "claude-haiku-4-5-20251001"
    );
}

#[test]
fn foundry_background_models_use_the_primary_deployment_or_the_haiku_pin() {
    let dir = noa_code_tools::tempdir().unwrap();
    for (pin, expected) in [
        ("", "main-deployment"),
        ("small-deployment", "small-deployment"),
    ] {
        let launch = json!({"env":{
            "CLAUDE_CODE_USE_BEDROCK": "0",
            "CLAUDE_CODE_USE_VERTEX": "0",
            "CLAUDE_CODE_USE_FOUNDRY": "1",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL": pin,
            "ANTHROPIC_SMALL_FAST_MODEL": ""
        }});
        let settings = Settings::load_with_managed(
            dir.path(),
            None,
            InstructionSources::ALL,
            Some(("--settings".into(), launch.as_object().unwrap().clone())),
            &dir.path().join("managed"),
        )
        .unwrap();
        assert!(settings.fast_mode_disabled());
        assert_eq!(
            settings
                .hook_model(Backend::Anthropic, None, "main-deployment")
                .unwrap(),
            expected
        );
        assert_eq!(
            settings.web_fetch_model("main-deployment").unwrap(),
            expected
        );
    }
}

#[test]
fn personal_model_aliases_resolve_through_the_active_family_default() {
    let root = noa_code_tools::tempdir().unwrap();
    let launch = json!({
        "model": "sonnet",
        "env": {
            "ANTHROPIC_DEFAULT_SONNET_MODEL": "claude-sonnet-4-6",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL": "claude-fable-5-2"
        }
    });
    let settings = Settings::load(
        root.path(),
        None,
        InstructionSources::ALL,
        Some(("--settings".into(), launch.as_object().unwrap().clone())),
    )
    .unwrap();
    assert_eq!(settings.main_model_id("sonnet"), "claude-sonnet-4-6");
    assert_eq!(settings.main_model_id("haiku"), "claude-haiku-5-5");
}

#[test]
fn prompt_hook_model_resolves_the_background_default_and_explicit_alias() {
    let root = noa_code_tools::tempdir().unwrap();
    let launch = json!({
        "availableModels": ["sonnet"],
        "env": {
            "ANTHROPIC_DEFAULT_HAIKU_MODEL": "claude-haiku-4-5-20251001",
            "ANTHROPIC_SMALL_FAST_MODEL": "older-background-model",
            "ANTHROPIC_DEFAULT_SONNET_MODEL": "claude-sonnet-4-6"
        }
    });
    let settings = Settings::load(
        root.path(),
        None,
        InstructionSources::ALL,
        Some(("--settings".into(), launch.as_object().unwrap().clone())),
    )
    .unwrap();
    assert_eq!(
        settings
            .hook_model(Backend::Anthropic, None, "claude-opus-5-5")
            .unwrap(),
        "claude-haiku-4-5-20251001"
    );
    assert_eq!(
        settings
            .hook_model(Backend::Anthropic, Some("sonnet"), "claude-opus-5-5")
            .unwrap(),
        "claude-sonnet-4-6"
    );
    assert!(
        settings
            .hook_model(Backend::Anthropic, Some("opus"), "claude-opus-5-5")
            .is_err()
    );
}

#[test]
fn opusplan_uses_the_newest_permitted_planning_model_or_stays_on_sonnet() {
    let root = noa_code_tools::tempdir().unwrap();
    for (allowed, planner) in [
        (vec!["sonnet", "opus"], Some("claude-opus-5-5")),
        (
            vec!["sonnet", "claude-opus-4-1", "claude-opus-4-6"],
            Some("claude-opus-4-6"),
        ),
        (vec!["sonnet"], Some("claude-sonnet-5-5")),
        (vec!["opus"], None),
    ] {
        let launch = json!({
            "availableModels": allowed,
            "env": {
                "ANTHROPIC_DEFAULT_SONNET_MODEL": "claude-sonnet-5-5",
                "ANTHROPIC_DEFAULT_OPUS_MODEL": "claude-opus-5-5"
            }
        });
        let settings = Settings::load(
            root.path(),
            None,
            InstructionSources::ALL,
            Some(("--settings".into(), launch.as_object().unwrap().clone())),
        )
        .unwrap();
        assert_eq!(
            settings.opus_plan_models(),
            planner.map(|opus| ("claude-sonnet-5-5".into(), opus.into())),
        );
    }
}

#[test]
fn haiku_uses_the_configured_sonnet_only_when_the_plan_model_is_permitted() {
    let root = noa_code_tools::tempdir().unwrap();
    for (allowed, plan) in [
        (vec!["haiku", "sonnet"], "claude-sonnet-4-6"),
        (vec!["haiku"], "claude-haiku-5-5"),
    ] {
        let launch = json!({
            "availableModels": allowed,
            "env": {
                "ANTHROPIC_DEFAULT_HAIKU_MODEL": "claude-haiku-5-5",
                "ANTHROPIC_DEFAULT_SONNET_MODEL": "claude-sonnet-4-6"
            }
        });
        let settings = Settings::load(
            root.path(),
            None,
            InstructionSources::ALL,
            Some(("--settings".into(), launch.as_object().unwrap().clone())),
        )
        .unwrap();
        assert_eq!(
            settings.request_model(Backend::Anthropic, "haiku", true),
            plan
        );
        assert_eq!(
            settings.request_model(Backend::Anthropic, "haiku", false),
            "claude-haiku-5-5"
        );
    }
}

#[test]
fn fallback_models_use_one_layer_and_drop_primary_duplicates_and_blocked_models() {
    let layers = [
        json!({"fallbackModel": ["would-merge"]}),
        json!({
            "fallbackModel": ["opus", "sonnet", "claude-sonnet-5-5", "blocked", "haiku", "gateway", "extra"],
            "availableModels": ["opus", "sonnet", "haiku", "gateway", "extra", "would-merge"]
        }),
    ]
    .map(|layer| layer.as_object().unwrap().clone());
    let settings = Settings {
        model_policy: Arc::new(ModelPolicy::from_layers(&layers, &[])),
        layers: layers.into(),
        ..Settings::default()
    };
    assert_eq!(
        settings.fallback_models(None, "claude-opus-5-5"),
        ["claude-sonnet-5-5", "claude-haiku-5-5", "gateway"]
    );
    assert_eq!(
        settings.fallback_models(Some(" haiku , , sonnet "), "claude-opus-5-5"),
        ["claude-haiku-5-5", "claude-sonnet-5-5"]
    );
    assert!(
        settings
            .fallback_models(Some(""), "claude-opus-5-5")
            .is_empty()
    );
}

#[test]
fn refusal_fallbacks_follow_the_documented_category_map_and_model_policy() {
    let settings = |layers: &[Value]| {
        let layers: Vec<_> = layers
            .iter()
            .map(|layer| layer.as_object().unwrap().clone())
            .collect();
        Settings {
            model_policy: Arc::new(ModelPolicy::from_layers(&layers, &[])),
            layers,
            ..Settings::default()
        }
    };
    let open = settings(&[]);
    let pairs = |model: &str| open.refusal_fallbacks(model);
    let both = [
        ("bio", "claude-opus-5".to_owned()),
        ("cyber", "claude-opus-4-8".to_owned()),
    ];
    assert_eq!(pairs("claude-opus-5-5"), both);
    assert_eq!(pairs("claude-opus-5-5[1m]"), both);
    assert_eq!(pairs("claude-fable-5-2"), both);
    assert_eq!(
        pairs("claude-sonnet-5-5"),
        [("cyber", "claude-sonnet-5".to_owned())]
    );
    assert_eq!(
        pairs("claude-opus-5"),
        [("cyber", "claude-opus-4-8".to_owned())]
    );
    assert!(pairs("claude-haiku-5-5").is_empty());
    assert!(pairs("gateway-model").is_empty());
    let limited = settings(&[json!({"availableModels": ["claude-opus-5"]})]);
    assert_eq!(
        limited.refusal_fallbacks("claude-opus-5-5"),
        [("bio", "claude-opus-5".to_owned())]
    );
    let disabled = settings(&[json!({"env": {"CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK": "1"}})]);
    assert!(disabled.refusal_fallbacks("claude-opus-5-5").is_empty());
    assert_eq!(open.switch_models_on_flag(), None);
    let ask = settings(&[
        json!({"switchModelsOnFlag": true}),
        json!({"switchModelsOnFlag": false}),
    ]);
    assert_eq!(ask.switch_models_on_flag(), Some(false));
}

#[test]
fn settings_effort_uses_the_model_entry_within_the_highest_scope() {
    let settings = Settings {
        layers: [
            json!({"modelSettings": {"claude-sonnet-5-5": {"effortLevel": "xhigh"}}}),
            json!({"effortLevel": "medium", "modelSettings": {
                "claude-haiku-5-5": {"effortLevel": "low"}
            }}),
        ]
        .map(|layer| layer.as_object().unwrap().clone())
        .into(),
        ..Settings::default()
    };
    assert_eq!(
        settings.resolve_effort("claude-sonnet-5-5", None, "high", None),
        "medium"
    );
    assert_eq!(
        settings.resolve_effort("claude-haiku-5-5-20261101", None, "high", None),
        "low"
    );
}

#[test]
fn settings_effort_applies_the_lowest_cap_to_flag_and_environment_levels() {
    let settings = Settings {
        layers: [
            json!({"maxEffortLevel": "low", "modelSettings": {
                "claude-sonnet-5-5": {"maxEffortLevel": "max"}
            }}),
            json!({"maxEffortLevel": "medium"}),
        ]
        .map(|layer| layer.as_object().unwrap().clone())
        .into(),
        ..Settings::default()
    };
    for (model, requested, environment, expected) in [
        ("claude-sonnet-5-5", Some("xhigh"), None, "medium"),
        ("claude-sonnet-5-5", Some("low"), Some("high"), "medium"),
        ("claude-sonnet-5-5", Some("high"), Some("low"), "low"),
        ("claude-sonnet-5-5", Some("low"), Some("auto"), "medium"),
        ("claude-haiku-5-5", Some("high"), Some("max"), "low"),
    ] {
        assert_eq!(
            settings.resolve_effort(model, requested, "high", environment),
            expected
        );
    }
}

#[test]
fn settings_effort_without_a_cap_honors_the_api_default() {
    let settings = Settings::default();
    for value in ["auto", "unset"] {
        assert_eq!(
            settings.resolve_effort("claude-sonnet-5-5", Some("low"), "high", Some(value)),
            "auto"
        );
    }
}

#[test]
fn simple_system_prompt_honors_model_thresholds_and_env_overrides() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let load = |value: Option<&str>| {
        let explicit = value.map(|v| {
            let raw = format!(r#"{{"env":{{"CLAUDE_CODE_SIMPLE_SYSTEM_PROMPT":"{v}"}}}}"#);
            read_override(OsStr::new(&raw)).unwrap()
        });
        Settings::load_with_managed(
            cwd,
            None,
            InstructionSources::default(),
            explicit,
            &cwd.join("managed"),
        )
        .unwrap()
    };
    let unset = load(None);
    assert!(!unset.simple_system_prompt("claude-haiku-4-5-20251001"));
    assert!(!unset.simple_system_prompt("claude-sonnet-5"));
    assert!(!unset.simple_system_prompt("claude-opus-4-7"));
    assert!(unset.simple_system_prompt("claude-haiku-4-6"));
    assert!(unset.simple_system_prompt("claude-sonnet-5-1"));
    assert!(unset.simple_system_prompt("claude-opus-4-8"));
    assert!(unset.simple_system_prompt("claude-opus-5"));
    let forced_short = load(Some("1"));
    assert!(forced_short.simple_system_prompt("claude-opus-4-7"));
    for off in ["0", "false", "no", "off", "FALSE"] {
        let forced_full = load(Some(off));
        assert!(!forced_full.simple_system_prompt("claude-opus-5"), "{off}");
    }
}
