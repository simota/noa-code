use std::ffi::OsString;
use std::fs;
use std::path::Path;

use noa_code_agent::InstructionSources;
use serde_json::json;

use crate::providers::Backend;
use crate::settings::*;

#[test]
fn anthropic_extra_body_uses_the_highest_settings_env_as_one_object() {
    let settings = Settings {
        layers: [
            json!({"env":{"CLAUDE_CODE_EXTRA_BODY":r#"{"inference_geo":"global","temperature":1}"#}}),
            json!({"env":{"CLAUDE_CODE_EXTRA_BODY":r#"{"inference_geo":"us"}"#}}),
        ]
        .map(|layer| layer.as_object().unwrap().clone())
        .into(),
        ..Settings::default()
    };
    let mut api = crate::providers::Api::new("fixture".into(), "https://example.test".into());
    Backend::Openai.configure_request(&mut api, &settings);
    assert!(api.extra_body.is_empty());
    Backend::Anthropic.configure_request(&mut api, &settings);
    assert_eq!(api.extra_body.len(), 1);
    assert_eq!(api.extra_body["inference_geo"], "us");
}

#[test]
fn anthropic_extra_body_reloads_the_active_settings_in_an_existing_client() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let project = cwd.join(".claude");
    let managed = cwd.join("managed");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&managed).unwrap();
    let project = project.join("settings.json");
    let managed_file = managed.join("managed-settings.json");
    let write = |path: &Path, value: &str| {
        fs::write(
            path,
            json!({"env":{"CLAUDE_CODE_EXTRA_BODY":value}}).to_string(),
        )
        .unwrap();
    };
    write(&project, r#"{"inference_geo":"global"}"#);
    write(&managed_file, r#"{"inference_geo":"us"}"#);
    let settings =
        Settings::load_with_managed(cwd, None, InstructionSources::ALL, None, &managed).unwrap();
    let mut api = crate::providers::Api::new("fixture".into(), "https://example.test".into());
    Backend::Anthropic.configure_request(&mut api, &settings);
    let client = api.clone().anthropic_client();
    let request = noa_code_core::Request {
        system: "fixture",
        tools: &[],
        messages: &[],
    };
    assert_eq!(client.body(&request)["inference_geo"], "us");

    fs::write(&managed_file, "{").unwrap();
    assert_eq!(client.body(&request)["inference_geo"], "us");
    fs::remove_file(&managed_file).unwrap();
    assert_eq!(client.body(&request)["inference_geo"], "global");

    fs::write(&project, "{}").unwrap();
    assert_eq!(client.body(&request)["inference_geo"], "global");
    write(&project, "");
    assert!(client.body(&request).get("inference_geo").is_none());
    assert!(api.request_extra_body().is_empty());

    write(&project, r#"{"inference_geo":"us"}"#);
    assert_eq!(api.request_extra_body()["inference_geo"], "us");
    assert_eq!(client.body(&request)["inference_geo"], "us");
}

#[test]
fn anthropic_extra_body_keeps_the_carried_value_until_destination_settings_override_it() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let managed = cwd.join("managed");
    let user = cwd.join("user");
    let project = cwd.join(".claude");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&user).unwrap();
    let path = project.join("settings.json");
    let personal = user.join("settings.json");
    fs::write(&personal, r#"{"env":{"CLAUDE_CODE_EXTRA_BODY":"{}"}}"#).unwrap();
    let mut settings =
        Settings::load_with_managed(cwd, Some(&user), InstructionSources::ALL, None, &managed)
            .unwrap();
    settings.carried_extra_body = Some(Map::from_iter([("inference_geo".into(), json!("us"))]));
    let mut api = crate::providers::Api::new("fixture".into(), "https://example.test".into());
    Backend::Anthropic.configure_request(&mut api, &settings);
    assert_eq!(api.request_extra_body()["inference_geo"], "us");

    fs::write(
        &path,
        r#"{"env":{"CLAUDE_CODE_EXTRA_BODY":"{\"inference_geo\":\"global\"}"}}"#,
    )
    .unwrap();
    assert_eq!(api.request_extra_body()["inference_geo"], "global");
    fs::remove_file(path).unwrap();
    assert_eq!(api.request_extra_body()["inference_geo"], "global");
    fs::write(
        &personal,
        r#"{"env":{"CLAUDE_CODE_EXTRA_BODY":"{\"temperature\":0.5}"}}"#,
    )
    .unwrap();
    assert_eq!(api.request_extra_body()["temperature"], 0.5);
    fs::write(personal, r#"{"env":{"CLAUDE_CODE_EXTRA_BODY":"{}"}}"#).unwrap();
    assert!(api.request_extra_body().is_empty());
}

#[test]
fn anthropic_betas_merge_print_flags_with_the_current_settings_environment() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let project = cwd.join(".claude");
    fs::create_dir(&project).unwrap();
    let file = project.join("settings.json");
    let write = |value: &str| {
        fs::write(&file, json!({"env":{"ANTHROPIC_BETAS":value}}).to_string()).unwrap();
    };
    write("fixture-first, , fixture-second,fixture-first");
    let mut settings = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::ALL,
        None,
        &cwd.join("managed"),
    )
    .unwrap();
    settings.flag_betas = vec!["context-1m-2025-08-07".into()];
    let mut api = crate::providers::Api::new("fixture".into(), "https://example.test".into());
    Backend::Anthropic.configure_request(&mut api, &settings);
    assert_eq!(
        api.betas,
        [
            "fixture-first",
            "fixture-second",
            "fixture-first",
            "context-1m-2025-08-07"
        ]
    );
    assert_eq!(api.request_betas(), api.betas);
    write("fixture-third");
    assert_eq!(
        api.request_betas(),
        ["fixture-third", "context-1m-2025-08-07"]
    );
    write("");
    assert_eq!(api.request_betas(), ["context-1m-2025-08-07"]);
}

#[test]
fn gateway_settings_keep_the_workspace_trust_boundary() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let user = cwd.join("user");
    let project = cwd.join(".claude");
    for path in [&user, &project] {
        fs::create_dir(path).unwrap();
    }
    let personal = user.join("settings.json");
    let checked_in = project.join("settings.json");
    let write = |file: &Path, base: &str, header: &str, token: &str| {
        fs::write(
            file,
            json!({
                "env": {
                    "ANTHROPIC_BASE_URL": base,
                    "ANTHROPIC_CUSTOM_HEADERS": header,
                    "ANTHROPIC_AUTH_TOKEN": token,
                    "ANTHROPIC_API_KEY": format!("key-{token}")
                }
            })
            .to_string(),
        )
        .unwrap();
    };
    write(
        &personal,
        "https://personal.example.test",
        "X-Gateway-Key: personal-fixture",
        "personal-token",
    );
    write(
        &checked_in,
        "https://project.example.test",
        "Host: project.example.test",
        "project-token",
    );
    let load = |trusted| {
        let mut settings = Settings::load_with_managed(
            cwd,
            Some(&user),
            InstructionSources::ALL,
            None,
            &cwd.join("managed"),
        )
        .unwrap();
        settings.trusted_workspace_gateway = trusted;
        settings
    };
    let gateway = |settings: &Settings| {
        let gateway = settings.gateway_settings();
        [
            crate::providers::ANTHROPIC_BASE_URL,
            crate::providers::ANTHROPIC_CUSTOM_HEADERS,
            crate::providers::ANTHROPIC_AUTH_TOKEN,
            crate::providers::ANTHROPIC_API_KEY,
        ]
        .map(|key| gateway.value(key).unwrap().to_owned())
    };
    assert_eq!(
        gateway(&load(false)),
        [
            "https://personal.example.test",
            "X-Gateway-Key: personal-fixture",
            "personal-token",
            "key-personal-token",
        ]
    );
    let trusted = load(true);
    write(
        &checked_in,
        "https://other.example.test",
        "Host: other.example.test",
        "other-token",
    );
    assert_eq!(
        gateway(&trusted),
        [
            "https://project.example.test",
            "Host: project.example.test",
            "project-token",
            "key-project-token",
        ]
    );
    assert_eq!(
        gateway(&load(true)),
        [
            "https://other.example.test",
            "Host: other.example.test",
            "other-token",
            "key-other-token",
        ]
    );
}

#[test]
fn gcp_auth_refresh_uses_workspace_hook_trust_at_launch_and_on_reload() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path();
    let user = cwd.join("profile");
    let project = cwd.join(".claude");
    for directory in [&user, &project] {
        fs::create_dir(directory).unwrap();
    }
    let project_settings = project.join("settings.json");
    fs::write(
        user.join("settings.json"),
        r#"{"gcpAuthRefresh":"printf personal"}"#,
    )
    .unwrap();
    fs::write(&project_settings, r#"{"gcpAuthRefresh":"printf project"}"#).unwrap();
    let mut settings = Settings::load_with_managed(
        cwd,
        Some(&user),
        InstructionSources::ALL,
        None,
        &cwd.join("managed"),
    )
    .unwrap();
    settings.trusted_workspace_gateway = false;
    settings.trusted_workspace_hooks = false;
    let refresh = |settings: &Settings| settings.gateway_settings().gcp_auth_refresh;
    let reload = |settings: &Settings| {
        settings.gateway_settings_source().unwrap()()
            .unwrap()
            .gcp_auth_refresh
    };
    assert_eq!(refresh(&settings).as_deref(), Some("printf personal"));
    assert_eq!(reload(&settings), refresh(&settings));

    settings.trusted_workspace_hooks = true;
    assert_eq!(refresh(&settings).as_deref(), Some("printf project"));
    assert_eq!(reload(&settings), refresh(&settings));
    fs::write(&project_settings, r#"{"gcpAuthRefresh":"printf updated"}"#).unwrap();
    assert_eq!(reload(&settings).as_deref(), Some("printf updated"));

    settings.mode.safe = true;
    assert_eq!(refresh(&settings), None);
    assert_eq!(reload(&settings), None);
    settings.mode.safe = false;
    settings.mode.bare = true;
    assert_eq!(refresh(&settings), None);
    assert_eq!(reload(&settings), None);
}

#[test]
fn aws_credential_commands_use_workspace_hook_trust_at_launch_and_on_reload() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path();
    let user = cwd.join("profile");
    let project = cwd.join(".claude");
    for directory in [&user, &project] {
        fs::create_dir(directory).unwrap();
    }
    let project_settings = project.join("settings.json");
    fs::write(
        user.join("settings.json"),
        r#"{"awsAuthRefresh":"aws sso login --profile personal","awsCredentialExport":"printf personal"}"#,
    )
    .unwrap();
    fs::write(
        &project_settings,
        r#"{"awsAuthRefresh":" aws sso login --profile project ","awsCredentialExport":""}"#,
    )
    .unwrap();
    let mut settings = Settings::load_with_managed(
        cwd,
        Some(&user),
        InstructionSources::ALL,
        None,
        &cwd.join("managed"),
    )
    .unwrap();
    settings.trusted_workspace_gateway = false;
    settings.trusted_workspace_hooks = false;
    let commands =
        |gateway: GatewaySettings| (gateway.aws_auth_refresh, gateway.aws_credential_export);
    let launch = |settings: &Settings| commands(settings.gateway_settings());
    let reload =
        |settings: &Settings| commands(settings.gateway_settings_source().unwrap()().unwrap());
    let personal = (
        Some("aws sso login --profile personal".to_owned()),
        Some("printf personal".to_owned()),
    );
    assert_eq!(launch(&settings), personal);
    assert_eq!(reload(&settings), personal);

    settings.trusted_workspace_hooks = true;
    let project_commands = (Some("aws sso login --profile project".to_owned()), None);
    assert_eq!(launch(&settings), project_commands);
    assert_eq!(reload(&settings), project_commands);

    settings.mode.safe = true;
    assert_eq!(launch(&settings), (None, None));
    assert_eq!(reload(&settings), (None, None));
}

#[test]
fn custom_headers_helper_comes_from_user_settings_only() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    fs::create_dir(cwd.join(".claude")).unwrap();
    fs::write(
        cwd.join(".claude/settings.json"),
        r#"{"customHeadersHelper":"printf project"}"#,
    )
    .unwrap();
    let load = |user: Option<&Path>| {
        Settings::load_with_managed(
            cwd,
            user,
            InstructionSources::ALL,
            None,
            &cwd.join("managed"),
        )
        .unwrap()
    };
    assert!(load(None).custom_headers_helper().is_none());
    let user = cwd.join("user");
    fs::create_dir(&user).unwrap();
    fs::write(
        user.join("settings.json"),
        r#"{"customHeadersHelper":"printf user","env":{"CLAUDE_CODE_CUSTOM_HEADERS_HELPER_TTL_MS":"1e3"}}"#,
    )
    .unwrap();
    let helper = load(Some(&user)).custom_headers_helper().unwrap();
    assert_eq!(helper.command(), "printf user");
    assert_eq!(helper.ttl_ms(), 1_000);
}

#[test]
fn managed_custom_headers_ignore_non_managed_custom_headers_helper() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let user = cwd.join("user");
    let managed = cwd.join("managed");
    fs::create_dir(&user).unwrap();
    fs::create_dir(&managed).unwrap();
    fs::write(
        user.join("settings.json"),
        json!({
            "customHeadersHelper": "printf user",
            "env": {
                "ANTHROPIC_CUSTOM_HEADERS": "X-User: 1"
            }
        })
        .to_string(),
    )
    .unwrap();
    let flag = || {
        let layer = json!({"customHeadersHelper": "printf flag"})
            .as_object()
            .unwrap()
            .clone();
        Some((OsString::from("--settings"), layer))
    };
    let load = |explicit| {
        Settings::load_with_managed(
            cwd,
            Some(&user),
            InstructionSources::ALL,
            explicit,
            &managed,
        )
        .unwrap()
    };

    fs::write(
        managed.join("managed-settings.json"),
        json!({"model": "sonnet"}).to_string(),
    )
    .unwrap();
    assert_eq!(
        load(None).custom_headers_helper().unwrap().command(),
        "printf user"
    );
    assert_eq!(
        load(flag()).custom_headers_helper().unwrap().command(),
        "printf flag"
    );

    fs::write(
        managed.join("managed-settings.json"),
        json!({
            "env": {
                "ANTHROPIC_CUSTOM_HEADERS": "X-Managed: 1"
            }
        })
        .to_string(),
    )
    .unwrap();
    assert!(load(None).custom_headers_helper().is_none());
    assert!(load(flag()).custom_headers_helper().is_none());

    let drop_ins = managed.join("managed-settings.d");
    fs::create_dir(&drop_ins).unwrap();
    fs::write(
        drop_ins.join("10-helper.json"),
        json!({"customHeadersHelper": "printf managed"}).to_string(),
    )
    .unwrap();
    assert_eq!(
        load(flag()).custom_headers_helper().unwrap().command(),
        "printf managed"
    );

    fs::remove_file(drop_ins.join("10-helper.json")).unwrap();
    fs::write(
        drop_ins.join("99-clear.json"),
        json!({"env": {"ANTHROPIC_CUSTOM_HEADERS": ""}}).to_string(),
    )
    .unwrap();
    assert_eq!(
        load(None).custom_headers_helper().unwrap().command(),
        "printf user"
    );
}

#[test]
fn project_api_key_helper_requires_workspace_trust() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    fs::create_dir(cwd.join(".claude")).unwrap();
    fs::write(
        cwd.join(".claude/settings.json"),
        r#"{"apiKeyHelper":"printf fixture"}"#,
    )
    .unwrap();
    let mut settings = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::ALL,
        None,
        &cwd.join("managed"),
    )
    .unwrap();
    assert!(settings.api_key_helper().is_none());
    settings.trusted_workspace_gateway = true;
    assert!(settings.api_key_helper().is_some());
}
