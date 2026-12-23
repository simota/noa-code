use super::*;

#[tokio::test]
async fn declared_marketplaces_take_precedence_without_erasing_the_user_registration() {
    let managed = noa_code_tools::tempdir().unwrap();
    let workspace = noa_code_tools::tempdir().unwrap();
    let config = noa_code_tools::tempdir().unwrap();
    let user_market = workspace.path().join("personal");
    let managed_market = workspace.path().join("managed");
    for root in [&user_market, &managed_market] {
        fs::create_dir_all(root.join(".claude-plugin")).unwrap();
        fs::create_dir_all(root.join("demo/.claude-plugin")).unwrap();
        fs::write(root.join(".claude-plugin/marketplace.json"), r#"{"name":"team","owner":{"name":"Fixture"},"plugins":[{"name":"demo","source":"./demo"}]}"#).unwrap();
        fs::write(
            root.join("demo/.claude-plugin/plugin.json"),
            r#"{"name":"demo"}"#,
        )
        .unwrap();
    }
    let sources = InstructionSources::ALL;
    let settings = || {
        Settings::load_with_managed(
            workspace.path(),
            Some(config.path()),
            sources,
            None,
            managed.path(),
        )
        .unwrap()
    };
    let discover = |settings: &Settings| {
        Catalog::discover(
            workspace.path(),
            Some(config.path()),
            sources,
            &[],
            settings,
            &settings.permissions,
            false,
        )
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
            panic!("expected plugin management command");
        };
        let settings = settings();
        let workspace = workspace.path();
        let config = config.path();
        async move {
            command
                .run(workspace, Some(config), sources, &[], &settings, false)
                .await
        }
    };
    run(&["marketplace", "add", "./personal"]).await.unwrap();
    run(&["install", "demo@team"]).await.unwrap();
    assert_eq!(
        discover(&settings()).active[0].root(),
        user_market.join("demo")
    );
    let user_settings = config.path().join("settings.json");
    let user_registry = config.path().join("plugins/known_marketplaces.json");
    let original = (
        fs::read(&user_settings).unwrap(),
        fs::read(&user_registry).unwrap(),
    );
    let managed_settings = managed.path().join("managed-settings.json");
    let managed_source = json!({"source":"directory","path":managed_market});
    fs::write(
        &managed_settings,
        json!({
            "additionalMarketplaces":{"team":{"source":managed_source,"autoUpdate":false}},
            "enabledPlugins":{"demo@team":true},
        })
        .to_string(),
    )
    .unwrap();
    assert!(
        discover(&settings()).active.is_empty(),
        "the previous source must not load while the managed registration is pending"
    );
    let sync = || {
        let settings = settings();
        let workspace = workspace.path();
        let config = config.path();
        async move {
            Catalog::reconcile_managed_plugins(
                workspace,
                Some(config),
                sources,
                &settings,
                &settings.permissions,
            )
            .await
            .errors
        }
    };
    assert_eq!(sync().await, Vec::<String>::new());
    assert_eq!(
        discover(&settings()).active[0].root(),
        managed_market.join("demo")
    );
    let managed_registry = config.path().join("plugins/noa_managed_marketplaces.json");
    let first = fs::read(&managed_registry).unwrap();
    assert_eq!(sync().await, Vec::<String>::new());
    assert_eq!(fs::read(&managed_registry).unwrap(), first);
    assert!(
        run(&["marketplace", "remove", "team"])
            .await
            .unwrap_err()
            .contains("managed settings")
    );
    assert!(
        run(&["marketplace", "add", "./personal"])
            .await
            .unwrap_err()
            .contains("managed settings")
    );

    let manifest = managed_market.join(".claude-plugin/marketplace.json");
    fs::write(
        &managed_settings,
        json!({
            "extraKnownMarketplaces":{"team":{"source":{"source":"file","path":manifest}}},
            "additionalMarketplaces":{"team":{"source":{"source":"directory","path":user_market}}},
            "enabledPlugins":{"demo@team":true},
        })
        .to_string(),
    )
    .unwrap();
    assert!(discover(&settings()).active.is_empty());
    assert_eq!(sync().await, Vec::<String>::new());
    let second = fs::read(&managed_registry).unwrap();
    let first: Value = serde_json::from_slice(&first).unwrap();
    let second: Value = serde_json::from_slice(&second).unwrap();
    assert_ne!(
        first["team"]["cacheNamespace"],
        second["team"]["cacheNamespace"]
    );
    assert_eq!(
        discover(&settings()).active[0].root(),
        managed_market.join("demo")
    );
    fs::write(
        &manifest,
        r#"{"name":"different","plugins":[{"name":"demo","source":"./demo"}]}"#,
    )
    .unwrap();
    assert!(
        run(&["marketplace", "update", "team"])
            .await
            .unwrap_err()
            .contains("differs")
    );
    assert!(discover(&settings()).active.is_empty());
    fs::write(
        &managed_settings,
        json!({
            "extraKnownMarketplaces":{"team":{"source":managed_source}},
            "strictKnownMarketplaces":[],
        })
        .to_string(),
    )
    .unwrap();
    assert!(sync().await[0].contains("allowed marketplace list"));
    assert!(discover(&settings()).active.is_empty());

    fs::remove_file(managed_settings).unwrap();
    assert_eq!(
        discover(&settings()).active[0].root(),
        user_market.join("demo")
    );
    assert_eq!(
        (
            fs::read(user_settings).unwrap(),
            fs::read(user_registry).unwrap()
        ),
        original
    );
}

#[tokio::test]
async fn managed_plugins_follow_catalog_renames_and_preserve_administrator_controls() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let config = cwd.join("config");
    let market = cwd.join("market");
    let policy_path = cwd.join("policy/managed-settings.json");
    let personal = config.join("settings.json");
    let catalog_path = market.join(".claude-plugin/marketplace.json");
    let write = |file: &Path, value: &Value| {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, value.to_string()).unwrap();
    };
    let admin = json!({
        "extraKnownMarketplaces":{"team":{"source":{"source":"directory","path":market},"autoUpdate":true}},
        "enabledPlugins":{"former@team":true,"blocked@team":false},
        "pluginConfigs":{
            "former@team":{"options":{"label":"Inherited Value","color":"old-color"}},
            "current@team":{"options":{"color":"explicit-color"}}
        }
    });
    let preferences = json!({"enabledPlugins":{"current@team":false,"restricted@team":true},
        "pluginConfigs":{"current@team":{"options":{"label":"personal"}}}});
    write(&policy_path, &admin);
    write(&personal, &preferences);
    for name in ["former", "blocked", "current", "restricted"] {
        write(
            &market.join(name).join(".claude-plugin/plugin.json"),
            &json!({
                "name":name,"version":"1.0.0","userConfig":{
                    "label":{"type":"string","title":"Label","description":"Fixture label"},
                    "color":{"type":"string","title":"Color","description":"Fixture color"}
                }
            }),
        );
    }
    let publish = |entries: Value, renames: Value| {
        write(
            &catalog_path,
            &json!({"name":"team","plugins":entries,"renames":renames}),
        );
    };
    publish(
        json!([{"name":"former","source":"./former"},{"name":"blocked","source":"./blocked"}]),
        json!({}),
    );
    let sources = InstructionSources::ALL;
    let settings = || {
        Settings::load_with_managed(
            cwd,
            Some(&config),
            sources,
            None,
            policy_path.parent().unwrap(),
        )
        .unwrap()
    };
    let discover = |settings: &Settings| {
        Catalog::discover(
            cwd,
            Some(&config),
            sources,
            &[],
            settings,
            &settings.permissions,
            true,
        )
    };
    let initial = settings();
    let provisioned = Catalog::reconcile_managed_plugins(
        cwd,
        Some(&config),
        sources,
        &initial,
        &initial.permissions,
    )
    .await;
    assert!(provisioned.errors.is_empty(), "{:?}", provisioned.errors);
    assert!(provisioned.changed);
    assert_eq!(discover(&initial).active[0].name(), "former");

    let replacement_offers = json!([{"name":"current","source":"./current"},{"name":"restricted","source":"./restricted"}]);
    publish(
        replacement_offers.clone(),
        json!({"former":"middle","middle":"current","blocked":"restricted"}),
    );
    let store = Store::new(cwd, Some(&config), sources, &initial.permissions);
    let updates = store.auto_update_plugins(&initial, true).await.unwrap();
    assert!(updates.errors.is_empty(), "{:?}", updates.errors);
    assert_eq!(updates.updated, ["current@team"]);
    let active = discover(&initial);
    assert_eq!(
        active
            .active
            .iter()
            .map(LocalPlugin::name)
            .collect::<Vec<_>>(),
        ["current"]
    );
    assert_eq!(
        active.active[0].user_config_values()["label"],
        "Inherited Value"
    );
    assert_eq!(
        active.active[0].user_config_values()["color"],
        "explicit-color"
    );
    assert_eq!(active.notices.len(), 1);
    assert!(active.notices[0].contains("Renamed to \"current\""));
    assert_eq!(discover(&initial).notices, active.notices);
    let entry = active
        .configuration_entry("current@team", cwd, sources)
        .unwrap();
    assert!(!entry.writable);
    let configured = store.configuration_plugin(&entry, &initial).unwrap();
    assert_eq!(configured.user_config_values()["label"], "Inherited Value");
    let denied = store
        .save_plugin_options(
            &entry,
            Map::from_iter([("label".into(), json!("edited"))]),
            &initial,
        )
        .unwrap_err();
    assert!(denied.contains("managed by your organization"), "{denied}");
    let alias_denied = store
        .with_managed(&initial.managed_plugins)
        .toggle_in_session(Action::Enable, "restricted@team", || Ok(discover(&initial)))
        .unwrap_err();
    assert!(
        alias_denied.contains("locked by managed settings"),
        "{alias_denied}"
    );
    assert_eq!(fs::read_to_string(&policy_path).unwrap(), admin.to_string());
    assert_eq!(
        fs::read_to_string(&personal).unwrap(),
        preferences.to_string()
    );

    let mut denied_admin = admin.clone();
    denied_admin["enabledPlugins"]["current@team"] = json!(false);
    write(&policy_path, &denied_admin);
    let denied = discover(&settings());
    assert!(denied.active.is_empty());
    assert!(denied.notices[0].contains("Replacement current@team is disabled"));

    write(&policy_path, &admin);
    publish(
        replacement_offers,
        json!({"former":null,"blocked":"restricted"}),
    );
    let retired = discover(&settings());
    assert!(retired.active.is_empty());
    assert!(retired.notices[0].contains("Removed from the \"team\" marketplace"));
    assert_eq!(fs::read_to_string(policy_path).unwrap(), admin.to_string());
    assert_eq!(
        fs::read_to_string(personal).unwrap(),
        preferences.to_string()
    );
}
