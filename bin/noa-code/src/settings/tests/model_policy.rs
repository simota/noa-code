use std::ffi::OsStr;
use std::fs;

use noa_code_agent::InstructionSources;
use serde_json::json;

use crate::providers::Backend;
use crate::settings::model_policy::remove_managed_model_pins;
use crate::settings::settings_files::read_override;
use crate::settings::*;

#[test]
fn model_allowlists_merge_until_a_managed_list_applies() {
    let root = noa_code_tools::tempdir().unwrap();
    let cwd = root.path();
    let user = cwd.join("user");
    let managed = cwd.join("managed");
    for directory in [&user, &managed, &cwd.join(".claude")] {
        fs::create_dir(directory).unwrap();
    }
    fs::write(
        user.join("settings.json"),
        r#"{"availableModels":["opus","claude-sonnet-5"]}"#,
    )
    .unwrap();
    fs::write(
        cwd.join(".claude/settings.json"),
        r#"{"availableModels":["haiku","claude-sonnet-5"]}"#,
    )
    .unwrap();
    let flag = json!({"availableModels":["claude-opus-5"],"availableModelsMatch":"exact"});
    let load = || {
        Settings::load_with_managed(
            cwd,
            Some(&user),
            InstructionSources::ALL,
            Some(("{}".into(), flag.as_object().unwrap().clone())),
            &managed,
        )
        .unwrap()
    };
    let settings = load();
    assert_eq!(
        settings.configured_models().collect::<Vec<_>>(),
        ["opus", "claude-sonnet-5", "haiku", "claude-opus-5"]
    );
    assert!(settings.allows_model("claude-opus-5-5"));
    assert!(!settings.allows_model("claude-opus-4-7"));
    assert!(settings.allows_model("claude-sonnet-5-5"));
    assert!(settings.allows_model("claude-haiku-5-5"));

    let policy = managed.join("managed-settings.json");
    fs::write(
        &policy,
        r#"{"availableModels":[],"availableModelsMatch":"exact"}"#,
    )
    .unwrap();
    let settings = load();
    assert!(!settings.allows_model("claude-opus-5-5"));
    assert_eq!(
        settings.default_session_model().unwrap(),
        noa_code_anthropic::DEFAULT_MODEL
    );
}

#[test]
fn managed_exact_allowlists_limit_versions_and_the_default_route() {
    let root = noa_code_tools::tempdir().unwrap();
    let cwd = root.path();
    let managed = cwd.join("managed");
    fs::create_dir(&managed).unwrap();
    let list = json!({
        "availableModels": ["opus", "claude-opus-5", "claude-sonnet-4-5", "haiku"],
        "availableModelsMatch": "exact"
    });
    let file = managed.join("managed-settings.json");
    fs::write(&file, list.to_string()).unwrap();
    let load =
        || Settings::load_with_managed(cwd, None, InstructionSources::ALL, None, &managed).unwrap();
    let settings = load();
    for model in [
        "claude-opus-5",
        "claude-sonnet-4-5-20250929[1m]",
        "claude-haiku-5-5",
    ] {
        assert!(settings.allows_model(model), "{model}");
    }
    for model in [
        "claude-opus-5-5",
        "claude-opus-4-7",
        "claude-sonnet-5-5",
        "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "claude-sonnet-4-5@20250929",
    ] {
        assert!(!settings.allows_model(model), "{model}");
    }
    assert_eq!(settings.launch_model("opus").unwrap(), "claude-opus-5");
    assert_eq!(settings.default_session_model().unwrap(), "claude-opus-5");
    assert_eq!(
        settings.launch_model("claude-opus-5-5").unwrap(),
        "claude-opus-5"
    );

    fs::write(
        &file,
        r#"{"availableModels":["sonnet","claude-sonnet-4-6"],"availableModelsMatch":"exact"}"#,
    )
    .unwrap();
    let settings = load();
    assert_eq!(
        settings.launch_model("sonnet").unwrap(),
        "claude-sonnet-4-6"
    );
    assert_eq!(
        settings.default_session_model().unwrap(),
        "claude-sonnet-4-6"
    );
}

#[test]
fn managed_model_denials_apply_to_versions_deployments_and_default() {
    let root = noa_code_tools::tempdir().unwrap();
    let cwd = root.path();
    let managed = cwd.join("managed");
    fs::create_dir(&managed).unwrap();
    let file = managed.join("managed-settings.json");
    let flag = json!({"deniedModels": ["sonnet", "haiku"]});
    let load = || {
        Settings::load_with_managed(
            cwd,
            None,
            InstructionSources::ALL,
            Some(("{}".into(), flag.as_object().unwrap().clone())),
            &managed,
        )
        .unwrap()
    };
    let mut policy = json!({
        "deniedModels": ["claude-opus-5-5", "claude-opus-5-0", "default", "best", "opusplan"],
        "modelOverrides": {"claude-opus-5-5": "tenant/primary"}
    });
    fs::write(&file, policy.to_string()).unwrap();
    let settings = load();
    for model in [
        "claude-opus-5-5",
        "claude-opus-5-5-20251001[1m]",
        "us.anthropic.claude-opus-5-5-20251001-v1:0",
        "claude-opus-5-5@20251001",
        "tenant/primary[1m]",
        "claude-opus-5",
    ] {
        assert!(!settings.allows_model(model), "{model}");
    }
    for model in [
        "claude-opus-4-8",
        "claude-opus-5-50",
        "claude-sonnet-5-5",
        "default",
    ] {
        assert!(settings.allows_model(model), "{model}");
    }
    assert_eq!(settings.default_session_model().unwrap(), "claude-opus-4-8");
    assert_eq!(
        settings.launch_model("tenant/primary").unwrap(),
        "claude-opus-4-8"
    );
    assert_eq!(
        settings
            .hook_model(
                Backend::Anthropic,
                Some("tenant/primary"),
                "claude-sonnet-5-5"
            )
            .unwrap(),
        "claude-sonnet-5-5"
    );
    assert_eq!(
        settings.subagent_model(
            Some("tenant/primary"),
            "claude-haiku-5-5",
            "claude-sonnet-5-5",
            false
        ),
        ("claude-haiku-5-5".into(), Some("tenant/primary".into()))
    );

    policy["deniedModels"] = json!(["claude-opus-5", "tenant/legacy"]);
    policy["modelOverrides"]["claude-sonnet-4-5"] = json!("tenant/legacy");
    fs::write(&file, policy.to_string()).unwrap();
    let settings = load();
    assert!(!settings.allows_model("claude-opus-5-50"));
    assert!(!settings.allows_model("claude-sonnet-4-5"));
    assert!(settings.allows_model("claude-opus-4-8"));

    policy["availableModels"] = json!(["opus", "haiku", "sonnet", "claude-fable-5-2"]);
    policy["deniedModels"] = json!(["opus"]);
    policy["availableModelsMatch"] = json!("exact");
    fs::write(&file, policy.to_string()).unwrap();
    assert_eq!(load().default_session_model().unwrap(), "claude-sonnet-5-5");
    policy["enforceAvailableModels"] = json!(true);
    fs::write(&file, policy.to_string()).unwrap();
    assert_eq!(load().default_session_model().unwrap(), "claude-haiku-5-5");
    policy["deniedModels"] = json!(["opus", "sonnet", "haiku"]);
    fs::write(&file, policy.to_string()).unwrap();
    assert!(
        load()
            .default_session_model()
            .unwrap_err()
            .contains("deniedModels")
    );
}

#[test]
fn host_managed_settings_drop_model_pins_and_keep_allowlists() {
    let mut layer = json!({
        "model": "old-model",
        "fallbackModel": ["old-fallback"],
        "modelOverrides": {"sonnet": "old-binding"},
        "modelPicker": {"options": [{"model": "old-model"}]},
        "availableModels": ["sonnet"],
        "env": {"ANTHROPIC_BETAS": "fixture-beta"}
    })
    .as_object()
    .unwrap()
    .clone();
    remove_managed_model_pins(&mut layer);
    assert_eq!(
        Value::Object(layer),
        json!({
            "availableModels": ["sonnet"],
            "env": {"ANTHROPIC_BETAS": "fixture-beta"}
        })
    );
}

#[test]
fn managed_model_overrides_pair_with_the_managed_allowlist() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let user = cwd.join("user");
    let managed = cwd.join("managed");
    fs::create_dir(&user).unwrap();
    fs::create_dir(&managed).unwrap();
    fs::write(
        user.join("settings.json"),
        r#"{"modelOverrides":{"claude-sonnet-4-6":"user-sonnet","claude-opus-4-6":"user-opus"}}"#,
    )
    .unwrap();
    let (_, flag) = read_override(OsStr::new(
        r#"{"modelOverrides":{"claude-sonnet-4-6":"flag-sonnet"}}"#,
    ))
    .unwrap();
    let load = || {
        Settings::load_with_managed(
            cwd,
            Some(&user),
            InstructionSources::ALL,
            Some(("{}".into(), flag.clone())),
            &managed,
        )
        .unwrap()
    };
    assert_eq!(
        load().model_overrides(),
        &BTreeMap::from([
            ("claude-opus-4-6".into(), "user-opus".into()),
            ("claude-sonnet-4-6".into(), "flag-sonnet".into()),
        ])
    );
    let managed_file = managed.join("managed-settings.json");
    fs::write(&managed_file, r#"{"availableModels":["sonnet"]}"#).unwrap();
    assert!(load().model_overrides().is_empty());
    let drop_ins = managed.join("managed-settings.d");
    fs::create_dir(&drop_ins).unwrap();
    fs::write(
        drop_ins.join("10-models.json"),
        r#"{"modelOverrides":{"claude-sonnet-4-6":"managed-sonnet"}}"#,
    )
    .unwrap();
    assert_eq!(
        load().model_overrides(),
        &BTreeMap::from([("claude-sonnet-4-6".into(), "managed-sonnet".into())])
    );
}
