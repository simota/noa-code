use super::*;

#[tokio::test]
async fn command_plugin_source_install_load_update_refresh_and_disable_policy() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let workspace = fixture.path().join("work");
    let config = fixture.path().join("config");
    let managed = fixture.path().join("managed");
    let market = fixture.path().join("market");
    let rendered = fixture.path().join("rendered");
    let ran_file = fixture.path().join("ran");
    let changed_ran = fixture.path().join("changed-ran");
    let cwd_capture = fixture.path().join("cwd-capture");
    for dir in [&workspace, &config, &managed, &market] {
        fs::create_dir_all(dir).unwrap();
    }
    let write_plugin = |body: &str, version: &str| {
        fs::create_dir_all(rendered.join(".claude-plugin")).unwrap();
        fs::create_dir_all(rendered.join("skills/fmt")).unwrap();
        fs::write(
            rendered.join(".claude-plugin/plugin.json"),
            json!({"name": "formatter", "version": version}).to_string(),
        )
        .unwrap();
        fs::write(rendered.join("skills/fmt/SKILL.md"), body).unwrap();
    };
    write_plugin("Format v1.", "1.0.0");

    let cmd_v1 = format!(
        "pwd > '{}'; printf x >> '{}'; printf '%s\\n' '{}'",
        cwd_capture.display(),
        ran_file.display(),
        rendered.display()
    );
    let write_market = |cmd: &str| {
        fs::create_dir_all(market.join(".claude-plugin")).unwrap();
        fs::write(
            market.join(".claude-plugin/marketplace.json"),
            json!({
                "name": "tools",
                "owner": {"name": "Team"},
                "plugins": [{
                    "name": "formatter",
                    "version": "9.9.9",
                    "source": {
                        "source": "command",
                        "command": cmd,
                        "timeout": 30
                    }
                }]
            })
            .to_string(),
        )
        .unwrap();
    };
    write_market(&cmd_v1);

    let sources = InstructionSources::ALL;
    let load_settings =
        || Settings::load_with_managed(&workspace, Some(&config), sources, None, &managed).unwrap();
    let settings = load_settings();
    let store = Store::new(&workspace, Some(&config), sources, &settings.permissions)
        .with_managed(&settings.managed_plugins);
    store
        .marketplace(MarketplaceCommand::Add {
            source: market.clone(),
            scope: WriteScope::User,
            sparse: Vec::new(),
            json: false,
        })
        .await
        .unwrap();
    store
        .install("formatter@tools", None, WriteScope::User, false, &settings)
        .await
        .unwrap();

    let expected_home = std::env::home_dir().unwrap().canonicalize().unwrap();
    let captured_cwd = PathBuf::from(fs::read_to_string(&cwd_capture).unwrap().trim())
        .canonicalize()
        .unwrap();
    assert_eq!(captured_cwd, expected_home);

    let installed_path = config.join("plugins/installed_plugins.json");
    let installed: Value = serde_json::from_slice(&fs::read(&installed_path).unwrap()).unwrap();
    let first_row = &installed["plugins"]["formatter@tools"][0];
    let first_version = first_row["version"].as_str().unwrap().to_owned();
    let first_cache = PathBuf::from(first_row["installPath"].as_str().unwrap());
    assert!(first_version.starts_with("1.0.0-"), "{first_version}");
    assert!(!first_version.starts_with("9.9.9"), "{first_version}");
    assert_eq!(first_row["commandSource"]["command"], cmd_v1);
    assert_eq!(first_row["commandSource"]["mode"], "copy");

    fs::remove_dir_all(&rendered).unwrap();
    let catalog = Catalog::discover(
        &workspace,
        Some(&config),
        sources,
        &[],
        &load_settings(),
        &settings.permissions,
        true,
    );
    assert_eq!(catalog.active.len(), 1);
    assert_eq!(catalog.active[0].name(), "formatter");

    write_plugin("Format v2.", "1.0.0");
    fs::write(
        config.join("settings.json"),
        json!({
            "enabledPlugins": {"formatter@tools": true},
            "env": {"DISABLE_AUTOUPDATER": "1"}
        })
        .to_string(),
    )
    .unwrap();
    let settings_no_autoupdate = load_settings();
    let refreshed = Store::new(
        &workspace,
        Some(&config),
        sources,
        &settings_no_autoupdate.permissions,
    )
    .refresh_command_plugins(&settings_no_autoupdate, true, false)
    .await
    .unwrap();
    assert_eq!(refreshed.updated, vec!["formatter@tools"]);

    let installed_after: Value =
        serde_json::from_slice(&fs::read(&installed_path).unwrap()).unwrap();
    let second_version = installed_after["plugins"]["formatter@tools"][0]["version"]
        .as_str()
        .unwrap()
        .to_owned();
    let second_cache = PathBuf::from(
        installed_after["plugins"]["formatter@tools"][0]["installPath"]
            .as_str()
            .unwrap(),
    );
    assert_ne!(second_version, first_version);
    assert_ne!(second_cache, first_cache);

    fs::write(
        config.join("settings.json"),
        json!({
            "enabledPlugins": {"formatter@tools": true},
            "env": {"CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"}
        })
        .to_string(),
    )
    .unwrap();
    write_plugin("Format v3.", "1.0.0");
    let runs_before_offline = fs::read(&ran_file).unwrap().len();
    let offline_settings = load_settings();
    let skipped = Store::new(
        &workspace,
        Some(&config),
        sources,
        &offline_settings.permissions,
    )
    .refresh_command_plugins(&offline_settings, true, false)
    .await
    .unwrap();
    assert!(skipped.updated.is_empty());
    assert_eq!(fs::read(&ran_file).unwrap().len(), runs_before_offline);

    fs::write(
        config.join("settings.json"),
        json!({"enabledPlugins": {"formatter@tools": true}}).to_string(),
    )
    .unwrap();
    fs::remove_dir_all(&second_cache).unwrap();
    assert!(!second_cache.exists());
    let restored_settings = load_settings();
    let restored = Store::new(
        &workspace,
        Some(&config),
        sources,
        &restored_settings.permissions,
    )
    .refresh_command_plugins(&restored_settings, true, true)
    .await
    .unwrap();
    assert_eq!(restored.updated, vec!["formatter@tools"]);

    let cmd_v2 = format!(
        "printf y >> '{}'; printf '%s\\n' '{}'",
        changed_ran.display(),
        rendered.display()
    );
    write_market(&cmd_v2);
    let unchanged = Store::new(
        &workspace,
        Some(&config),
        sources,
        &restored_settings.permissions,
    )
    .refresh_command_plugins(&restored_settings, true, false)
    .await
    .unwrap();
    assert!(unchanged.updated.is_empty());
    assert!(!changed_ran.exists());
    let catalog_changed = Catalog::discover(
        &workspace,
        Some(&config),
        sources,
        &[],
        &restored_settings,
        &restored_settings.permissions,
        true,
    );
    assert!(
        catalog_changed
            .errors
            .iter()
            .any(|error| error.contains("noa-code plugin update formatter@tools")),
        "{:?}",
        catalog_changed.errors
    );

    Store::new(
        &workspace,
        Some(&config),
        sources,
        &restored_settings.permissions,
    )
    .with_managed(&restored_settings.managed_plugins)
    .update_plugin(
        "formatter@tools",
        Some(WriteScope::User),
        false,
        &restored_settings,
        true,
    )
    .await
    .unwrap();
    assert!(changed_ran.exists());

    let policy_file = managed.join("managed-settings.json");
    for policy_json in [
        json!({"disableCommandPluginSources": true, "enabledPlugins": {"formatter@tools": true}}),
        json!({"allowManagedHooksOnly": true, "enabledPlugins": {"formatter@tools": true}}),
    ] {
        fs::write(&policy_file, policy_json.to_string()).unwrap();
        let runs_before = fs::read(&changed_ran).unwrap().len();
        let locked_settings = load_settings();
        let catalog_locked = Catalog::discover(
            &workspace,
            Some(&config),
            sources,
            &[],
            &locked_settings,
            &locked_settings.permissions,
            true,
        );
        assert!(catalog_locked.active.is_empty());
        assert!(
            catalog_locked
                .errors
                .iter()
                .any(|error| error.contains("Command-sourced plugins are disabled")),
            "{:?}",
            catalog_locked.errors
        );
        let blocked_store = Store::new(
            &workspace,
            Some(&config),
            sources,
            &locked_settings.permissions,
        )
        .with_managed(&locked_settings.managed_plugins);
        assert!(
            blocked_store
                .install(
                    "formatter@tools",
                    None,
                    WriteScope::User,
                    false,
                    &locked_settings,
                )
                .await
                .is_err()
        );
        assert!(
            blocked_store
                .update_plugin(
                    "formatter@tools",
                    Some(WriteScope::User),
                    false,
                    &locked_settings,
                    true,
                )
                .await
                .is_err()
        );
        let managed_report = Catalog::reconcile_managed_plugins(
            &workspace,
            Some(&config),
            sources,
            &locked_settings,
            &locked_settings.permissions,
        )
        .await;
        assert!(
            managed_report
                .errors
                .iter()
                .any(|error| error.contains("Command-sourced plugins are disabled")),
            "{:?}",
            managed_report.errors
        );
        let refresh_locked = blocked_store
            .refresh_command_plugins(&locked_settings, true, false)
            .await
            .unwrap();
        assert!(refresh_locked.updated.is_empty());
        assert_eq!(fs::read(&changed_ran).unwrap().len(), runs_before);
    }

    fs::write(
        &policy_file,
        json!({
            "allowManagedHooksOnly": true,
            "disableCommandPluginSources": false
        })
        .to_string(),
    )
    .unwrap();
    let allowed_settings = load_settings();
    let catalog_allowed = Catalog::discover(
        &workspace,
        Some(&config),
        sources,
        &[],
        &allowed_settings,
        &allowed_settings.permissions,
        true,
    );
    assert_eq!(catalog_allowed.active.len(), 1);
}

#[tokio::test]
async fn command_plugin_source_link_mode_and_dependency_rules() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let workspace = fixture.path().join("work");
    let config = fixture.path().join("config");
    let managed = fixture.path().join("managed");
    let market = fixture.path().join("market");
    let linked_src = fixture.path().join("linked-src");
    let consumer_src = market.join("consumer");
    for dir in [
        &workspace,
        &config,
        &managed,
        &market,
        &linked_src,
        &consumer_src,
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::create_dir_all(linked_src.join(".claude-plugin")).unwrap();
    fs::create_dir_all(linked_src.join("skills/lint")).unwrap();
    fs::write(
        linked_src.join(".claude-plugin/plugin.json"),
        json!({"name": "linter", "version": "1.2.0"}).to_string(),
    )
    .unwrap();
    fs::write(linked_src.join("skills/lint/SKILL.md"), "Lint code.").unwrap();

    fs::create_dir_all(consumer_src.join(".claude-plugin")).unwrap();
    fs::write(
        consumer_src.join(".claude-plugin/plugin.json"),
        json!({
            "name": "consumer",
            "dependencies": [{"name": "linter", "version": "1.2.0"}]
        })
        .to_string(),
    )
    .unwrap();

    fs::create_dir_all(market.join(".claude-plugin")).unwrap();
    fs::write(
        market.join(".claude-plugin/marketplace.json"),
        json!({
            "name": "sdk",
            "owner": {"name": "Team"},
            "plugins": [
                {
                    "name": "linter",
                    "source": {
                        "source": "command",
                        "command": format!("printf '%s\\n' '{}'", linked_src.display()),
                        "mode": "link"
                    }
                },
                {
                    "name": "consumer",
                    "source": "./consumer",
                    "dependencies": [{"name": "linter", "version": "1.2.0"}]
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let sources = InstructionSources::ALL;
    let settings =
        Settings::load_with_managed(&workspace, Some(&config), sources, None, &managed).unwrap();
    let store = Store::new(&workspace, Some(&config), sources, &settings.permissions)
        .with_managed(&settings.managed_plugins);
    store
        .marketplace(MarketplaceCommand::Add {
            source: market.clone(),
            scope: WriteScope::User,
            sparse: Vec::new(),
            json: false,
        })
        .await
        .unwrap();

    let dep_error = store
        .install("consumer@sdk", None, WriteScope::User, false, &settings)
        .await
        .unwrap_err();
    assert!(dep_error.contains("linter@sdk"), "{dep_error}");

    store
        .install("linter@sdk", None, WriteScope::User, false, &settings)
        .await
        .unwrap();
    store
        .install("consumer@sdk", None, WriteScope::User, false, &settings)
        .await
        .unwrap();

    let settings =
        Settings::load_with_managed(&workspace, Some(&config), sources, None, &managed).unwrap();
    let external = Catalog::discover(
        &workspace,
        Some(&config),
        sources,
        &[],
        &settings,
        &settings.permissions,
        true,
    );
    let names: Vec<_> = external.active.iter().map(LocalPlugin::name).collect();
    assert!(names.contains(&"linter"), "{names:?} {:?}", external.errors);
    assert!(
        names.contains(&"consumer"),
        "{names:?} {:?}",
        external.errors
    );

    let inside = Catalog::discover(
        &linked_src.join("skills"),
        Some(&config),
        sources,
        &[],
        &settings,
        &settings.permissions,
        true,
    );
    assert!(!inside.active.iter().any(|plugin| plugin.name() == "linter"));
    assert!(
        inside
            .errors
            .iter()
            .any(|error| error.contains("sessions started inside its directory")),
        "{:?}",
        inside.errors
    );
}
