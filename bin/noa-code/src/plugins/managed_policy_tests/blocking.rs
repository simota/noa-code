use super::*;

#[tokio::test]
async fn managed_plugin_state_overrides_settings_and_blocks_mutations() {
    let managed = noa_code_tools::tempdir().unwrap();
    let workspace = noa_code_tools::tempdir().unwrap();
    let config = noa_code_tools::tempdir().unwrap();
    let market = workspace.path().join("market");
    let inline = workspace.path().join("inline");
    let manifest = market.join(".claude-plugin");
    fs::create_dir_all(&manifest).unwrap();
    for (root, name) in [
        (market.join("required"), "managed-copy"),
        (market.join("blocked"), "blocked"),
        (market.join("extra"), "extra"),
        (market.join("local-only"), "local-only"),
        (market.join("client"), "client"),
        (inline.join("required"), "required"),
        (inline.join("managed-copy"), "managed-copy"),
        (inline.join("blocked"), "blocked"),
    ] {
        let metadata = root.join(".claude-plugin");
        fs::create_dir_all(&metadata).unwrap();
        fs::write(
            metadata.join("plugin.json"),
            json!({"name":name}).to_string(),
        )
        .unwrap();
    }
    fs::write(manifest.join("marketplace.json"), r#"{"name":"local","owner":{"name":"Fixture"},"plugins":[{"name":"required","source":"./required"},{"name":"blocked","source":"./blocked"},{"name":"extra","source":"./extra"},{"name":"local-only","source":"./local-only"},{"name":"client","source":"./client","dependencies":["blocked"]}]}"#).unwrap();
    let settings = || {
        Settings::load_with_managed(
            workspace.path(),
            Some(config.path()),
            InstructionSources::ALL,
            None,
            managed.path(),
        )
        .unwrap()
    };
    let run = |arguments: &[&str]| {
        let cli = crate::Cli::try_parse_from(
            ["noa-code", "plugin"]
                .into_iter()
                .chain(arguments.iter().copied()),
        )
        .unwrap();
        let Some(crate::Command::Plugin {
            command: Command::Manage(command),
        }) = cli.command
        else {
            panic!("expected a management command");
        };
        let settings = settings();
        let cwd = workspace.path();
        let user = Some(config.path());
        async move {
            command
                .run(cwd, user, InstructionSources::ALL, &[], &settings, true)
                .await
        }
    };
    run(&["marketplace", "add", "./market"]).await.unwrap();
    run(&["install", "required@local"]).await.unwrap();
    run(&["install", "blocked@local"]).await.unwrap();
    run(&["disable", "required@local"]).await.unwrap();
    fs::write(
        managed.path().join("managed-settings.json"),
        r#"{"enabledPlugins":{"required@local":true,"blocked@local":true,"extra@local":false}}"#,
    )
    .unwrap();
    let fragments = managed.path().join("managed-settings.d");
    fs::create_dir(&fragments).unwrap();
    fs::write(
        fragments.join("10-plugins.json"),
        r#"{"enabledPlugins":{"local-only@local":true,"blocked@local":false,"required@local":"invalid"}}"#,
    )
    .unwrap();

    let settings = settings();
    let catalog = Catalog::discover(
        workspace.path(),
        Some(config.path()),
        InstructionSources::ALL,
        &[
            inline.join("required"),
            inline.join("managed-copy"),
            inline.join("blocked"),
        ],
        &settings,
        &settings.permissions,
        true,
    );
    assert_eq!(
        catalog
            .active
            .iter()
            .map(LocalPlugin::root)
            .collect::<Vec<_>>(),
        [
            market.join("required").canonicalize().unwrap(),
            market.join("local-only").canonicalize().unwrap(),
        ]
    );
    assert_eq!(
        catalog
            .errors
            .iter()
            .filter(|e| e.contains("locked by managed settings"))
            .count(),
        3
    );
    let store = manage::Store::new(
        workspace.path(),
        Some(config.path()),
        InstructionSources::ALL,
        &settings.permissions,
    )
    .with_managed(&settings.managed_plugins);
    let listing = store.list_json(&catalog.entries, true, None).unwrap();
    assert_eq!(listing["available"].as_array().unwrap().len(), 1);
    assert_eq!(listing["available"][0]["pluginId"], "client@local");
    assert!(listing["installed"].as_array().unwrap().iter().any(|row| {
        row["id"] == "local-only@local" && row["scope"] == "managed" && row["enabled"] == true
    }));
    let user_settings = config.path().join("settings.json");
    let before = fs::read(&user_settings).unwrap();
    for command in [
        &["disable", "required"][..],
        &["enable", "blocked@local"][..],
        &["install", "extra"][..],
        &["install", "blocked@local"][..],
        &["install", "client@local"][..],
        &["uninstall", "required@local"][..],
        &["marketplace", "remove", "local"][..],
    ] {
        let error = run(command)
            .await
            .expect_err("managed plugin state must apply");
        assert!(error.contains("managed settings"), "{command:?}: {error}");
    }
    run(&["disable", "--all"]).await.unwrap();
    assert_eq!(fs::read(user_settings).unwrap(), before);
    run(&["uninstall", "blocked@local"]).await.unwrap();
}

#[tokio::test]
async fn marketplace_policy_blocks_registered_sources_and_keeps_cleanup_available() {
    let managed = noa_code_tools::tempdir().unwrap();
    let workspace = noa_code_tools::tempdir().unwrap();
    let config = noa_code_tools::tempdir().unwrap();
    let market = workspace.path().join("market");
    let plugin = market.join("demo/.claude-plugin");
    let manifest = market.join(".claude-plugin/marketplace.json");
    fs::create_dir_all(&plugin).unwrap();
    fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    fs::write(
        plugin.join("plugin.json"),
        r#"{"name":"demo","version":"1.0.0"}"#,
    )
    .unwrap();
    fs::write(&manifest, r#"{"name":"local","owner":{"name":"Fixture"},"plugins":[{"name":"demo","source":"./demo"},{"name":"other","source":"./demo"}]}"#).unwrap();
    let run = |arguments: &[&str]| {
        let cli = crate::Cli::try_parse_from(
            ["noa-code", "plugin"]
                .into_iter()
                .chain(arguments.iter().copied()),
        )
        .unwrap();
        let Some(crate::Command::Plugin {
            command: Command::Manage(command),
        }) = cli.command
        else {
            panic!("expected a management command");
        };
        let settings = Settings::load_with_managed(
            workspace.path(),
            Some(config.path()),
            InstructionSources::ALL,
            None,
            managed.path(),
        )
        .unwrap();
        let cwd = workspace.path();
        let user = Some(config.path());
        async move {
            command
                .run(cwd, user, InstructionSources::ALL, &[], &settings, true)
                .await
        }
    };
    run(&["marketplace", "add", "./market"]).await.unwrap();
    run(&["install", "demo@local"]).await.unwrap();
    fs::write(
        managed.path().join("managed-settings.json"),
        r#"{"allowedMarketplaces":[]}"#,
    )
    .unwrap();

    let settings = Settings::load_with_managed(
        workspace.path(),
        Some(config.path()),
        InstructionSources::ALL,
        None,
        managed.path(),
    )
    .unwrap();
    let catalog = Catalog::discover(
        workspace.path(),
        Some(config.path()),
        InstructionSources::ALL,
        &[],
        &settings,
        &settings.permissions,
        true,
    );
    assert!(catalog.active.is_empty());
    assert!(!catalog.entries[0].enabled);
    assert!(catalog.entries[0].errors[0].contains("allowed marketplace list"));

    fs::write(&manifest, "invalid market data").unwrap();
    for command in [
        &["marketplace", "add", "./market"][..],
        &["marketplace", "add", "http://127.0.0.1:9/marketplace.json"][..],
        &["marketplace", "update", "local"][..],
        &["install", "other@local"][..],
        &["install", "other"][..],
        &["update", "demo@local"][..],
        &["details", "demo@local"][..],
    ] {
        let error = run(command)
            .await
            .expect_err("policy must reject the configured source");
        assert!(
            error.contains("allowed marketplace list"),
            "{command:?}: {error}"
        );
    }
    run(&["marketplace", "remove", "local"]).await.unwrap();
    assert!(manifest.is_file());
}

#[tokio::test]
async fn managed_source_block_skips_directory_plugins_and_refuses_scaffolding() {
    let managed = noa_code_tools::tempdir().unwrap();
    let workspace = noa_code_tools::tempdir().unwrap();
    let config = noa_code_tools::tempdir().unwrap();
    fs::write(
        managed.path().join("managed-settings.json"),
        r#"{"blockedMarketplaces":[{"source":"skills-dir"}]}"#,
    )
    .unwrap();
    for path in [
        config.path().join("skills/helper/.claude-plugin"),
        workspace
            .path()
            .join(".claude/skills/shared/.claude-plugin"),
    ] {
        fs::create_dir_all(&path).unwrap();
        let name = path
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        fs::write(path.join("plugin.json"), json!({"name":name}).to_string()).unwrap();
    }
    fs::write(
        config.path().join("settings.json"),
        r#"{"blockedMarketplaces":[],"strictPluginOnlyCustomization":false}"#,
    )
    .unwrap();
    let sources = InstructionSources::ALL;
    let settings = Settings::load_with_managed(
        workspace.path(),
        Some(config.path()),
        sources,
        None,
        managed.path(),
    )
    .unwrap();
    let catalog = Catalog::discover(
        workspace.path(),
        Some(config.path()),
        sources,
        &[],
        &settings,
        &settings.permissions,
        true,
    );
    assert!(catalog.entries.is_empty());
    assert!(catalog.active.is_empty());

    let cli =
        crate::Cli::try_parse_from(["noa-code", "plugin", "new", "fresh", "--force"]).unwrap();
    let Some(crate::Command::Plugin {
        command: Command::Manage(init),
    }) = cli.command
    else {
        panic!("expected plugin init");
    };
    let error = init
        .run(
            workspace.path(),
            Some(config.path()),
            sources,
            &[],
            &settings,
            true,
        )
        .await
        .expect_err("managed policy must refuse creation");
    assert!(
        error.contains("blocked by your organization's managed settings"),
        "{error}"
    );
    assert!(!config.path().join("skills/fresh").exists());
}

#[test]
fn a_managed_source_block_restores_the_root_skill_until_skills_are_locked() {
    let managed = noa_code_tools::tempdir().unwrap();
    let workspace = noa_code_tools::tempdir().unwrap();
    let config = noa_code_tools::tempdir().unwrap();
    let path = config.path().join("skills/helper");
    fs::create_dir_all(path.join(".claude-plugin")).unwrap();
    fs::create_dir_all(path.join("skills/nested")).unwrap();
    fs::write(
        path.join(".claude-plugin/plugin.json"),
        r#"{"name":"helper"}"#,
    )
    .unwrap();
    fs::write(path.join("SKILL.md"), "Root skill.").unwrap();
    fs::write(path.join("skills/nested/SKILL.md"), "Nested skill.").unwrap();

    let files = noa_code_tools::ContextFiles::with_skill_sources(
        workspace.path(),
        &[],
        None,
        Some(config.path()),
    );
    let reload = || {
        let sources = InstructionSources::ALL;
        let settings = Settings::load_with_managed(
            workspace.path(),
            Some(config.path()),
            sources,
            None,
            managed.path(),
        )
        .unwrap();
        let catalog = Catalog::discover(
            workspace.path(),
            Some(config.path()),
            sources,
            &[],
            &settings,
            &settings.permissions,
            true,
        );
        files.replace_plugins(
            catalog.active.into(),
            settings
                .managed_plugins
                .adopted_skill_sources(sources, true),
            settings
                .managed_plugins
                .locks(crate::settings::managed::Customization::Skills),
        )
    };
    assert_eq!(reload(), 2);
    assert_eq!(files.user_skill_source("helper"), Some("plugin"));
    let policy = managed.path().join("managed-settings.json");
    fs::write(&policy, r#"{"strictKnownMarketplaces":[]}"#).unwrap();
    assert_eq!(reload(), 0);
    assert_eq!(files.user_skill_source("helper"), Some("userSettings"));
    assert!(!files.user_skill("helper:nested"));
    fs::write(&policy, r#"{"strictPluginOnlyCustomization":["skills"]}"#).unwrap();
    assert_eq!(reload(), 0);
    assert!(!files.user_skill("helper"));
    fs::remove_file(&policy).unwrap();
    assert_eq!(reload(), 2);
}
