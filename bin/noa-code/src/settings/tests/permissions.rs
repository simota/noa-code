use std::ffi::OsStr;
use std::fs;
use std::path::Path;

use noa_code_agent::InstructionSources;
use serde_json::json;

use crate::settings::auto_mode::{read_personal_auto_mode, reset_personal_auto_mode};
use crate::settings::launch::LaunchMode;
use crate::settings::settings_files::read_override;
use crate::settings::*;

#[test]
fn plan_classifier_ignores_shared_project_settings_and_keeps_restrictive_preferences() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let user = cwd.join("user");
    let managed = cwd.join("managed");
    let project = cwd.join(".claude");
    for directory in [&user, &managed, &project] {
        fs::create_dir(directory).unwrap();
    }
    let disabled = r#"{"useAutoModeDuringPlan":false}"#;
    fs::write(project.join("settings.json"), disabled).unwrap();
    fs::write(
        managed.join("managed-settings.json"),
        r#"{"useAutoModeDuringPlan":true}"#,
    )
    .unwrap();
    let load = |sources, overrides| {
        Settings::load_with_managed(cwd, Some(&user), sources, overrides, &managed)
            .unwrap()
            .plan_auto_mode_preference()
            .0
    };
    assert!(load(InstructionSources::ALL, None));
    assert!(!load(
        InstructionSources::ALL,
        Some(read_override(disabled.as_ref()).unwrap())
    ));
    fs::write(user.join("settings.json"), disabled).unwrap();
    assert!(!load(InstructionSources::ALL, None));
    let without_user = InstructionSources {
        user: false,
        ..InstructionSources::ALL
    };
    assert!(load(without_user, None));
    fs::write(project.join("settings.local.json"), disabled).unwrap();
    assert!(!load(without_user, None));
    let project_only = InstructionSources {
        local: false,
        ..without_user
    };
    assert!(load(project_only, None));
    fs::write(managed.join("managed-settings.json"), disabled).unwrap();
    assert!(!load(project_only, None));
}

#[test]
fn auto_mode_setup_offer_can_be_dismissed_without_disabling_the_command() {
    let directory = noa_code_tools::tempdir().unwrap();
    let cwd = directory.path();
    let user = cwd.join("personal");
    let managed = cwd.join("managed");
    fs::create_dir(&user).unwrap();
    fs::write(
        user.join("settings.json"),
        r#"{"autoMode":{"environment":["$defaults"]}}"#,
    )
    .unwrap();
    let load = || {
        Settings::load_with_managed(cwd, Some(&user), InstructionSources::ALL, None, &managed)
            .unwrap()
    };
    let settings = load();
    assert!(settings.auto_mode_setup_offer_enabled());
    settings
        .save_auto_mode_field(
            &user,
            "environment",
            json!(["$defaults", "Fixture infrastructure"]),
        )
        .unwrap();
    assert!(!settings.auto_mode_setup_offer_enabled());
    settings
        .save_auto_mode_field(&user, "environment", json!(["$defaults"]))
        .unwrap();
    assert!(settings.auto_mode_setup_offer_enabled());
    settings.dismiss_auto_mode_setup_offer(&user).unwrap();
    assert!(!settings.auto_mode_setup_offer_enabled());
    let next = load();
    assert!(!next.auto_mode_setup_offer_enabled());
    assert!(next.auto_mode_setup_enabled());
    assert_eq!(
        read_personal_auto_mode(&user).unwrap(),
        Some(json!({"environment":["$defaults"]})),
    );
}

#[test]
fn auto_mode_reset_preserves_a_concurrent_change_to_the_reviewed_rules() {
    let user = noa_code_tools::tempdir().unwrap();
    let path = user.path().join("settings.json");
    fs::write(&path, r#"{"autoMode":{"allow":["Original"]}}"#).unwrap();
    let reviewed = read_personal_auto_mode(user.path()).unwrap().unwrap();
    let edited = r#"{"autoMode":{"allow":["Edited"]}}"#;
    fs::write(&path, edited).unwrap();
    let error = reset_personal_auto_mode(user.path(), &reviewed).unwrap_err();
    assert!(error.to_string().contains("changed during confirmation"));
    assert_eq!(fs::read_to_string(path).unwrap(), edited);
}

#[test]
fn auto_mode_uses_personal_flags_and_managed_rules_and_excludes_the_workspace() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let user = cwd.join("user");
    let managed = cwd.join("managed");
    let project = cwd.join(".claude");
    for directory in [&user, &managed, &project] {
        fs::create_dir(directory).unwrap();
    }
    fs::write(
        user.join("settings.json"),
        r#"{"autoMode":{"allow":["personal","$defaults","after defaults"],"classifyAllShell":true}}"#,
    ).unwrap();
    fs::write(
        managed.join("managed-settings.json"),
        r#"{"autoMode":{"allow":["$defaults","managed"],"hard_deny":["managed restriction"],"classifyAllShell":false}}"#,
    ).unwrap();
    for path in [
        project.join("settings.json"),
        project.join("settings.local.json"),
    ] {
        fs::write(
            path,
            r#"{"autoMode":{"allow":["untrusted"],"soft_deny":["untrusted"]}}"#,
        )
        .unwrap();
    }
    let launch = r#"{"autoMode":{"allow":["launch"],"environment":["launch infrastructure"]}}"#;
    let loaded = Settings::load_with_managed(
        cwd,
        Some(&user),
        InstructionSources::ALL,
        Some(read_override(launch.as_ref()).unwrap()),
        &managed,
    )
    .unwrap();
    let defaults = crate::auto_permission::Policy::from_layers([]);
    let default_allow = defaults.rules()["allow"][0].as_str();
    let policy = loaded.auto_mode_policy(None);
    assert_eq!(
        policy.rules()["allow"],
        [
            "personal",
            default_allow,
            "after defaults",
            "launch",
            "managed"
        ]
    );
    assert_eq!(policy.rules()["environment"], ["launch infrastructure"]);
    assert_eq!(policy.rules()["hard_deny"], ["managed restriction"]);
    assert_eq!(policy.rules()["soft_deny"], defaults.rules()["soft_deny"]);
    assert!(!policy.classify_all_shell);

    let updated = loaded.auto_mode_policy(Some(&json!({"allow":["live"]})));
    assert_eq!(
        updated.rules()["allow"],
        [
            "personal",
            default_allow,
            "after defaults",
            "live",
            "managed"
        ]
    );
    let cleared = loaded.auto_mode_policy(Some(&Value::Null));
    assert_eq!(
        cleared.rules()["allow"],
        ["personal", default_allow, "after defaults", "managed"]
    );
}

#[test]
fn restricted_launch_loads_managed_and_flag_permissions_only() {
    let root = noa_code_tools::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let user = cwd.join("user");
    let managed = cwd.join("managed");
    fs::create_dir(&user).unwrap();
    fs::create_dir(&managed).unwrap();
    fs::write(
        user.join("settings.json"),
        r#"{"permissions":{"deny":["Read"]}}"#,
    )
    .unwrap();
    fs::write(
        managed.join("managed-settings.json"),
        r#"{"permissions":{"deny":["Write"]}}"#,
    )
    .unwrap();
    let flags = json!({"permissions":{"deny":["NotebookEdit"]}});
    let policy = managed::PluginPolicy::read(&managed).unwrap();
    let loaded = |mode| {
        Settings::load_for_launch(
            &cwd,
            Some(&user),
            InstructionSources::ALL,
            Some((flags.to_string().into(), flags.as_object().unwrap().clone())),
            policy.clone(),
            mode,
        )
        .unwrap()
    };
    let normal = loaded(LaunchMode::default());
    assert!(!normal.permissions.permits_tool("read"));
    let restricted = loaded(LaunchMode {
        restricted: true,
        ..LaunchMode::default()
    });
    assert!(restricted.permissions.permits_tool("read"));
    assert!(!restricted.permissions.permits_tool("write"));
    assert!(!restricted.permissions.permits_tool("NotebookEdit"));
}

#[test]
fn plugin_only_policy_blocks_sdk_flag_hooks() {
    let root = noa_code_tools::tempdir().unwrap();
    fs::write(
        root.path().join("managed-settings.json"),
        r#"{"strictPluginOnlyCustomization":["hooks"]}"#,
    )
    .unwrap();
    let hooks = json!({"UserPromptSubmit":[{"hooks":[{"type":"command","command":"exit 2"}]}]});
    let allowed = Settings::default();
    allowed
        .directories
        .replace_flag_hooks(root.path(), hooks.clone());
    assert!(allowed.directories.has_prompt_hooks());

    let policy = managed::PluginPolicy::read(root.path()).unwrap();
    let locked = Settings::load_with_policy(
        root.path(),
        None,
        InstructionSources::default(),
        None,
        policy,
    )
    .unwrap();
    locked.directories.replace_flag_hooks(root.path(), hooks);
    assert!(!locked.directories.has_prompt_hooks());
}

#[test]
fn plugin_options_merge_user_and_managed_values_without_accepting_project_or_local_values() {
    let test = noa_code_tools::tempdir().unwrap();
    let cwd = test.path();
    let user = cwd.join("user");
    let managed = cwd.join("managed");
    std::fs::create_dir(&user).unwrap();
    std::fs::create_dir(&managed).unwrap();
    std::fs::create_dir(cwd.join(".claude")).unwrap();
    let write = |file: &Path, options: Value| {
        std::fs::write(
            file,
            json!({"pluginConfigs":{"fixture@market":{"options":options}}}).to_string(),
        )
        .unwrap();
    };
    write(
        &user.join("settings.json"),
        json!({"personal":true,"number":1}),
    );
    write(
        &managed.join("managed-settings.json"),
        json!({"number":2,"managed":"fixed"}),
    );
    write(
        &cwd.join(".claude/settings.json"),
        json!({"number":3,"from_project":true}),
    );
    write(
        &cwd.join(".claude/settings.local.json"),
        json!({"number":4,"from_local":true}),
    );
    let settings =
        Settings::load_with_managed(cwd, Some(&user), InstructionSources::ALL, None, &managed)
            .unwrap();
    assert_eq!(
        Value::Object(settings.plugin_option_values("fixture@market")),
        json!({"personal":true,"number":2,"managed":"fixed"})
    );
}

#[test]
fn permission_prompt_skips_and_isolate_peer_machines_honor_scopes() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let user = cwd.join("user");
    let managed = cwd.join("managed");
    fs::create_dir_all(cwd.join(".claude")).unwrap();
    fs::create_dir_all(&user).unwrap();
    fs::create_dir_all(&managed).unwrap();

    fs::write(
        cwd.join(".claude/settings.json"),
        r#"{"skipAutoPermissionPrompt":true,"skipDangerousModePermissionPrompt":true,"isolatePeerMachines":true,"autoConnectIde":true,"autoInstallIdeExtension":false}"#,
    )
    .unwrap();
    fs::write(
        managed.join("managed-settings.json"),
        r#"{"isolatePeerMachines":false}"#,
    )
    .unwrap();
    let project_only =
        Settings::load_with_managed(cwd, Some(&user), InstructionSources::ALL, None, &managed)
            .unwrap();
    assert!(project_only.needs_auto_mode_notice());
    assert!(!project_only.skip_dangerous_mode_permission_prompt());
    assert!(!project_only.skip_dangerous_mode_permission_prompt_background());
    assert!(project_only.isolate_peer_machines());
    assert!(!project_only.auto_connect_ide());
    assert!(project_only.auto_install_ide_extension());

    fs::write(
        cwd.join(".claude/settings.local.json"),
        r#"{"skipDangerousModePermissionPrompt":true}"#,
    )
    .unwrap();
    let with_local =
        Settings::load_with_managed(cwd, Some(&user), InstructionSources::ALL, None, &managed)
            .unwrap();
    assert!(with_local.skip_dangerous_mode_permission_prompt());
    assert!(!with_local.skip_dangerous_mode_permission_prompt_background());

    fs::write(
        user.join("settings.json"),
        r#"{"skipAutoPermissionPrompt":true,"skipDangerousModePermissionPrompt":true}"#,
    )
    .unwrap();
    fs::write(
        user.join(".claude.json"),
        r#"{"autoConnectIde":true,"autoInstallIdeExtension":false}"#,
    )
    .unwrap();
    let with_user =
        Settings::load_with_managed(cwd, Some(&user), InstructionSources::ALL, None, &managed)
            .unwrap();
    assert_eq!(with_user.focus_config, Some(user.join(".claude.json")));
    assert!(!with_user.needs_auto_mode_notice());
    assert!(with_user.skip_dangerous_mode_permission_prompt());
    assert!(with_user.skip_dangerous_mode_permission_prompt_background());
    assert!(with_user.auto_connect_ide());
    assert!(!with_user.auto_install_ide_extension());

    let override_off = read_override(OsStr::new(
        r#"{"env":{"CLAUDE_CODE_AUTO_CONNECT_IDE":"0","CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL":"1","CLAUDE_CODE_IDE_HOST_OVERRIDE":"10.0.0.2","CLAUDE_CODE_IDE_SKIP_VALID_CHECK":"1"}}"#,
    ))
    .unwrap();
    let overridden = Settings::load_with_managed(
        cwd,
        Some(&user),
        InstructionSources::ALL,
        Some(override_off),
        &managed,
    )
    .unwrap();
    assert!(!overridden.auto_connect_ide());
    assert!(!overridden.auto_install_ide_extension());
    assert_eq!(overridden.ide_host_override().as_deref(), Some("10.0.0.2"));
    assert!(overridden.ide_skip_valid_check());
}
