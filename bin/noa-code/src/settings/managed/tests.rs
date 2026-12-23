use serde_json::json;

use super::parent::ParentSettings;
use super::*;

#[test]
fn skill_marketplace_exceptions_require_an_admin_source_or_unpinned_official_identity() {
    let github = |repo: &str| json!({"source":"github","repo":repo});
    let pinned = json!({"source":"github","repo":"Admin/team","ref":"main","path":"market.json"});
    let admin = json!({
        "extraKnownMarketplaces": {"declared":{"source":github("Member/tools")}},
        "strictKnownMarketplaces": [
            {"source":"github","repo":"Admin/*","ref":"main","path":"market.json"},
            {"source":"hostPattern","hostPattern":"^github\\.com$"}
        ],
        "blockedMarketplaces": [github("Admin/blocked")]
    });
    let parent = ParentSettings::from_object(
        json!({
            "extraKnownMarketplaces":{"parent":{"source":github("Member/parent")}},
            "strictKnownMarketplaces":[github("Member/parent")],
            "allowManagedPermissionRulesOnly":true
        })
        .as_object()
        .unwrap(),
    );
    let mut admin = admin.as_object().unwrap().clone();
    admin.insert("parentSettingsBehavior".into(), json!("merge"));
    let policy = PluginPolicy::with_parent(Path::new("/"), vec![admin], Some(Arc::new(parent)));
    let permits = policy.skill_marketplace_policy();
    let official = github("anthropics/claude-plugins-official");
    let mut repinned = official.clone();
    repinned["ref"] = json!("main");
    let mut different_manifest = pinned.clone();
    different_manifest["path"] = json!("another.json");
    let mut wildcard_without_path = pinned.clone();
    wildcard_without_path
        .as_object_mut()
        .unwrap()
        .remove("path");
    let mut blocked = pinned.clone();
    blocked["repo"] = json!("Admin/blocked");
    let mut official_with_path = official.clone();
    official_with_path["path"] = json!("alt.json");
    for (name, source, expected) in [
        ("declared", github("Member/tools"), true),
        ("declared", github("Member/other"), false),
        ("parent", github("Member/parent"), false),
        ("custom", github("Member/tools"), false),
        ("team", pinned, true),
        ("team", different_manifest, false),
        ("team", wildcard_without_path, false),
        ("team", blocked, false),
        ("claude-plugins-official", official.clone(), true),
        ("claude-plugins-official", repinned, false),
        ("claude-plugins-official", official_with_path, false),
        ("claude-plugins-official", github("Member/tools"), false),
        ("claude-plugins-community", official.clone(), false),
        ("custom", official, false),
        (
            "agent-skills",
            json!({"source":"git","url":"https://github.com/anthropics/skills.git"}),
            true,
        ),
    ] {
        assert_eq!(permits(name, &source, None), expected, "{name}: {source}");
    }
}

#[test]
fn parent_sandbox_updates_shell_availability_when_the_admin_source_changes() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path();
    let parent = ParentSettings::from_argument(r#"{"sandbox":{"enabled":true}}"#).unwrap();
    let policy = PluginPolicy::read_with_parent(cwd, Some(Arc::new(parent))).unwrap();
    let rules = PermissionRules::default();
    policy.apply_permissions(cwd, &rules).unwrap();
    assert!(!rules.can_use_shell());
    let managed = cwd.join("managed-settings.json");
    fs::write(&managed, r#"{"parentSettingsBehavior":"first-wins"}"#).unwrap();
    policy
        .reload()
        .unwrap()
        .apply_permissions(cwd, &rules)
        .unwrap();
    assert!(rules.can_use_shell());
    fs::write(&managed, r#"{"parentSettingsBehavior":"merge"}"#).unwrap();
    policy
        .reload()
        .unwrap()
        .apply_permissions(cwd, &rules)
        .unwrap();
    assert!(!rules.can_use_shell());
}

#[test]
fn parent_permissions_reload_with_admin_opt_in_and_cannot_override_admin_locks() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path().join("work");
    let outside = fixture.path().join("outside");
    let admin = fixture.path().join("policy");
    for path in [&cwd, &outside, &admin] {
        fs::create_dir(path).unwrap();
    }
    let policy_file = admin.join("managed-settings.json");
    let parent = json!({
        "allowManagedPermissionRulesOnly": true,
        "parentSettingsBehavior": "merge",
        "disableSkillShellExecution": true,
        "outputStyle": "ignored",
        "availableModels": ["sonnet", "haiku"],
        "deniedModels": ["haiku"],
        "permissions": {
            "allow": ["Bash(fixture-parent)"],
            "deny": ["Read(/host.txt)", "Read(!./admin.txt)"],
            "ask": ["Bash(fixture-ask)", "Edit(!./admin.txt)"],
            "additionalDirectories": [outside],
            "disableBypassPermissionsMode": "disable",
            "defaultMode": "bypassPermissions"
        }
    });
    let parent = Arc::new(ParentSettings::from_object(parent.as_object().unwrap()));
    let raw = &parent.0;
    assert_eq!(raw["permissions"]["deny"], json!(["Read(/host.txt)"]));
    assert_eq!(raw["permissions"]["ask"], json!(["Bash(fixture-ask)"]));
    assert_eq!(
        raw["permissions"]["disableBypassPermissionsMode"],
        "disable"
    );
    assert!(raw["permissions"].get("defaultMode").is_none());
    assert!(raw.get("parentSettingsBehavior").is_none());
    assert!(raw.get("outputStyle").is_none());

    let mut policy = PluginPolicy::read_with_parent(&admin, Some(parent)).unwrap();
    let load = |policy: &PluginPolicy| {
        super::super::Settings::load_with_policy(
            &cwd,
            None,
            InstructionSources::ALL,
            None,
            policy.clone(),
        )
        .unwrap()
    };
    let settings = load(&policy);
    assert!(settings.allows_model("claude-sonnet-5-5"));
    assert!(!settings.allows_model("claude-haiku-5-5"));
    assert!(settings.directories.skill_shell_disabled());
    assert!(
        settings
            .permissions
            .validate_mode(noa_code_tools::ClaudePermissionMode::BypassPermissions)
            .is_err()
    );

    let rules = PermissionRules::default();
    let check = |policy: &PluginPolicy, host, admin, grants, lock| {
        policy.apply_permissions(&cwd, &rules).unwrap();
        assert_eq!(!rules.permits_context_file(&cwd.join("host.txt")), host);
        assert_eq!(!rules.permits_context_file(&cwd.join("admin.txt")), admin);
        assert_eq!(
            rules.additional_directories(),
            if grants {
                vec![outside.clone()]
            } else {
                vec![]
            }
        );
        assert_eq!(
            rules
                .shell_allow_patterns()
                .contains(&"fixture-parent".into()),
            grants
        );
        assert_eq!(rules.only_managed_permission_rules(), lock);
    };
    check(&policy, true, false, true, true);

    for (merge, lock) in [(false, false), (true, false), (true, true)] {
        let mut layer =
            json!({"permissions":{"deny":["Read(./admin.txt)"]}, "availableModels":["opus"]});
        if merge {
            layer["parentSettingsBehavior"] = json!("merge");
        }
        if lock {
            layer["allowManagedPermissionRulesOnly"] = json!(true);
        }
        fs::write(&policy_file, layer.to_string()).unwrap();
        policy = policy.reload().unwrap();
        check(&policy, merge, true, merge && !lock, merge);
        let settings = load(&policy);
        assert!(settings.allows_model("claude-opus-5-5"));
        assert!(!settings.allows_model("claude-sonnet-5-5"));
        assert_eq!(settings.directories.skill_shell_disabled(), merge);
    }
    fs::remove_file(&policy_file).unwrap();
    check(&policy.reload().unwrap(), true, false, true, true);
}

#[test]
fn file_policy_combines_allow_and_deny_sources_across_fragments() {
    let directory = noa_code_tools::tempdir().unwrap();
    let fragments = directory.path().join("managed-settings.d");
    fs::create_dir(&fragments).unwrap();
    fs::write(
        directory.path().join("managed-settings.json"),
        r#"{"strictKnownMarketplaces":[]}"#,
    )
    .unwrap();
    fs::write(fragments.join(".hidden.json"), "invalid but ignored").unwrap();
    assert!(
        !PluginPolicy::read(directory.path())
            .unwrap()
            .allows_skills_directory()
    );
    fs::write(
        fragments.join("10-allowed.json"),
        r#"{"strictKnownMarketplaces":[{"source":"skills-dir"}]}"#,
    )
    .unwrap();
    assert!(
        PluginPolicy::read(directory.path())
            .unwrap()
            .allows_skills_directory()
    );
    fs::write(
        fragments.join("20-blocked.json"),
        r#"{"blockedMarketplaces":[{"source":"skills-dir"}]}"#,
    )
    .unwrap();
    assert!(
        !PluginPolicy::read(directory.path())
            .unwrap()
            .allows_skills_directory()
    );
}

#[test]
fn locking_any_known_customization_blocks_adoption_and_files_validate_as_objects() {
    let directory = noa_code_tools::tempdir().unwrap();
    let fragments = directory.path().join("managed-settings.d");
    fs::create_dir(&fragments).unwrap();
    let base = directory.path().join("managed-settings.json");
    fs::write(
        &base,
        r#"{"strictPluginOnlyCustomization":["unknown-future-lock","hooks"]}"#,
    )
    .unwrap();
    fs::write(
        fragments.join("10-skills.json"),
        r#"{"strictPluginOnlyCustomization":["skills"]}"#,
    )
    .unwrap();
    let policy = PluginPolicy::read(directory.path()).unwrap();
    assert!(!policy.allows_skills_directory());
    assert!(policy.locks(Customization::Hooks));
    assert!(policy.locks(Customization::Skills));
    assert!(!policy.locks(Customization::Mcp));
    let malformed = fragments.join("90-malformed.json");
    fs::write(&malformed, "[]").unwrap();
    let error = PluginPolicy::read(directory.path())
        .err()
        .expect("a bad managed fragment must fail");
    assert!(error.to_string().contains("90-malformed.json"), "{error}");
}

#[test]
fn invalid_allowlist_and_customization_lock_fail_closed() {
    let directory = noa_code_tools::tempdir().unwrap();
    let path = directory.path().join("managed-settings.json");
    fs::write(&path, r#"{"strictKnownMarketplaces":"skills-dir"}"#).unwrap();
    assert!(
        !PluginPolicy::read(directory.path())
            .unwrap()
            .allows_skills_directory()
    );
    fs::write(&path, r#"{"strictPluginOnlyCustomization":{}}"#).unwrap();
    let policy = PluginPolicy::read(directory.path()).unwrap();
    assert!(!policy.allows_skills_directory());
    for surface in [
        Customization::Skills,
        Customization::Agents,
        Customization::Hooks,
        Customization::Mcp,
    ] {
        assert!(policy.locks(surface));
    }
}

#[test]
fn managed_hooks_and_mcp_locks_win_over_personal_and_explicit_settings() {
    let directory = noa_code_tools::tempdir().unwrap();
    let workspace = noa_code_tools::tempdir().unwrap();
    let user = noa_code_tools::tempdir().unwrap();
    let personal = r#"{"hooks":{"SessionEnd":[{"hooks":[{"type":"command","command":"true"}]}]}}"#;
    fs::write(user.path().join("settings.json"), personal).unwrap();
    let read = || {
        let explicit = super::super::read_override(personal.as_ref()).unwrap();
        super::super::Settings::load_with_managed(
            workspace.path(),
            Some(user.path()),
            InstructionSources::ALL,
            Some(explicit),
            directory.path(),
        )
        .unwrap()
    };
    assert!(read().directories.has_end_hooks());
    fs::write(
        directory.path().join("managed-settings.json"),
        r#"{"strictPluginOnlyCustomization":["hooks","mcp"]}"#,
    )
    .unwrap();
    let settings = read();
    assert!(!settings.directories.has_end_hooks());
    let sources = settings
        .managed_plugins
        .mcp_sources(InstructionSources::ALL);
    assert!(!sources.user && !sources.local && !sources.project);
}

#[test]
fn policy_helper_output_replaces_the_managed_file_and_a_failure_refuses_to_load() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let (cwd, user, policy) = (
        fixture.path().join("work"),
        fixture.path().join("user"),
        fixture.path().join("policy"),
    );
    for directory in [&cwd, &user, &policy] {
        fs::create_dir(directory).unwrap();
    }
    let output = fixture.path().join("output.json");
    let script = fixture.path().join("claude-policy");
    noa_code_tools::subprocess::write_executable(
        &script,
        format!("#!/bin/sh\ncat '{}'\n", output.display()),
    )
    .unwrap();
    fs::write(
        &output,
        r#"{"managedSettings":{"disableWorkflows":true,"cleanupPeriodDays":3}}"#,
    )
    .unwrap();
    fs::write(
        policy.join("managed-settings.json"),
        json!({"policyHelper":{"path":script},"cleanupPeriodDays":9}).to_string(),
    )
    .unwrap();
    fs::write(
        user.join("settings.json"),
        json!({"policyHelper":{"path":"/bin/false"}}).to_string(),
    )
    .unwrap();
    let load = || {
        super::super::Settings::load_with_managed(
            &cwd,
            Some(&user),
            InstructionSources::ALL,
            None,
            &policy,
        )
    };
    let settings = load().unwrap();
    assert!(settings.workflows_disabled());
    assert_eq!(
        settings.cleanup_period(),
        Some(std::time::Duration::from_secs(3 * 24 * 60 * 60))
    );
    helper::forget(&script);
    fs::write(&output, r#"{"other":true}"#).unwrap();
    let settings = load().unwrap();
    assert!(!settings.workflows_disabled());
    assert_eq!(
        settings.cleanup_period(),
        Some(std::time::Duration::from_secs(9 * 24 * 60 * 60))
    );
    helper::forget(&script);
    fs::write(&output, "not json").unwrap();
    let error = load().err().expect("a failed helper must refuse to load");
    assert!(error.contains("Policy helper"), "{error}");
    fs::write(
        policy.join("managed-settings.json"),
        r#"{"policyHelper":{"path":"relative/helper"}}"#,
    )
    .unwrap();
    assert!(load().is_err());
    helper::forget(&script);
}

#[test]
fn wsl_inherits_the_windows_policy_only_when_the_windows_source_opts_in() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let (windows, linux) = (fixture.path().join("windows"), fixture.path().join("linux"));
    for directory in [&windows, &linux] {
        fs::create_dir(directory).unwrap();
    }
    fs::write(linux.join("managed-settings.json"), r#"{"model":"linux"}"#).unwrap();
    let model = || {
        layers_with(&linux, Some(&windows))
            .unwrap()
            .iter()
            .rev()
            .find_map(|layer| layer.get("model").cloned())
    };
    assert_eq!(model(), Some(json!("linux")));
    fs::write(
        windows.join("managed-settings.json"),
        r#"{"model":"windows"}"#,
    )
    .unwrap();
    assert_eq!(model(), Some(json!("linux")));
    fs::create_dir(windows.join("managed-settings.d")).unwrap();
    fs::write(
        windows.join("managed-settings.d/10-wsl.json"),
        r#"{"wslInheritsWindowsSettings":true}"#,
    )
    .unwrap();
    assert_eq!(model(), Some(json!("windows")));
    fs::remove_file(windows.join("managed-settings.json")).unwrap();
    assert_eq!(model(), Some(json!("linux")));
}

#[test]
fn disable_command_plugin_sources_follows_allow_managed_hooks_only_and_exempts_declared_marketplaces()
 {
    let fixture = noa_code_tools::tempdir().unwrap();
    let workspace = fixture.path().join("work");
    let user = fixture.path().join("user");
    let policy_dir = fixture.path().join("policy");
    let drop_ins = policy_dir.join("managed-settings.d");
    for dir in [&workspace, &user, &policy_dir, &drop_ins] {
        fs::create_dir(dir).unwrap();
    }
    fs::write(
        user.join("settings.json"),
        r#"{"disableCommandPluginSources":true}"#,
    )
    .unwrap();
    let loaded = super::super::Settings::load_with_managed(
        &workspace,
        Some(&user),
        InstructionSources::ALL,
        None,
        &policy_dir,
    )
    .unwrap();
    assert!(!loaded.managed_plugins.command_plugin_sources_disabled());
    assert!(
        !loaded
            .managed_plugins
            .marketplace_headers_helper_blocked(Some("other"))
    );

    let managed_file = policy_dir.join("managed-settings.json");
    fs::write(
        &managed_file,
        json!({
            "allowManagedHooksOnly": true,
            "extraKnownMarketplaces": {
                "corp": {"source": {"source": "url", "url": "https://corp.example/market.json"}}
            }
        })
        .to_string(),
    )
    .unwrap();
    let policy = PluginPolicy::read(&policy_dir).unwrap();
    assert!(policy.command_plugin_sources_disabled());
    assert!(policy.marketplace_headers_helper_blocked(None));
    assert!(policy.marketplace_headers_helper_blocked(Some("other")));
    assert!(!policy.marketplace_headers_helper_blocked(Some("corp")));

    let override_file = drop_ins.join("10-allow.json");
    fs::write(&override_file, r#"{"disableCommandPluginSources":false}"#).unwrap();
    let policy = PluginPolicy::read(&policy_dir).unwrap();
    assert!(!policy.command_plugin_sources_disabled());
    assert!(!policy.marketplace_headers_helper_blocked(Some("other")));

    fs::write(&override_file, r#"{"disableCommandPluginSources":true}"#).unwrap();
    let policy = PluginPolicy::read(&policy_dir).unwrap();
    assert!(policy.command_plugin_sources_disabled());
    assert!(policy.marketplace_headers_helper_blocked(Some("other")));
    assert!(!policy.marketplace_headers_helper_blocked(Some("corp")));

    fs::remove_file(&managed_file).unwrap();
    fs::remove_file(&override_file).unwrap();
    let parent_disable_hooks = Arc::new(ParentSettings::from_object(
        json!({"disableAllHooks": true}).as_object().unwrap(),
    ));
    let policy = PluginPolicy::read_with_parent(&policy_dir, Some(parent_disable_hooks)).unwrap();
    assert!(policy.only_managed_hooks());
    assert!(!policy.command_plugin_sources_disabled());

    let parent_disable_cmd = Arc::new(ParentSettings::from_object(
        json!({"disableCommandPluginSources": true})
            .as_object()
            .unwrap(),
    ));
    let policy = PluginPolicy::read_with_parent(&policy_dir, Some(parent_disable_cmd)).unwrap();
    assert!(policy.command_plugin_sources_disabled());
}
