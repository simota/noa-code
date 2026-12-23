use super::*;

#[tokio::test]
async fn the_marketplace_stage_gives_up_at_its_deadline_and_otherwise_waits() {
    let slow = async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        Ok::<_, String>("added")
    };
    let error = within_marketplace_deadline(slow, Some(std::time::Duration::from_millis(10)))
        .await
        .unwrap_err();
    assert!(error.contains("within 10 ms"), "{error}");
    let slow = async {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        Ok::<_, String>("added")
    };
    assert_eq!(
        within_marketplace_deadline(slow, None).await.unwrap(),
        "added"
    );
}

#[tokio::test]
async fn safe_mode_keeps_managed_permissions_and_only_loads_forced_plugin_hooks() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let config = cwd.join("config");
    let managed = cwd.join("managed");
    let market = cwd.join("market");
    let forced = market.join("forced");
    fs::create_dir_all(forced.join(".claude-plugin")).unwrap();
    fs::create_dir_all(market.join(".claude-plugin")).unwrap();
    fs::create_dir_all(forced.join("skills/fixture")).unwrap();
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(&managed).unwrap();
    fs::write(
        forced.join("skills/fixture/SKILL.md"),
        "---\nname: fixture\ndescription: Skip managed skill\n---\nUnused.",
    )
    .unwrap();
    fs::write(
        forced.join(".claude-plugin/plugin.json"),
        json!({"name":"forced","hooks":{
            "SessionStart":[{"hooks":[{"type":"command","command":"touch forced-hook"}]}]
        }})
        .to_string(),
    )
    .unwrap();
    fs::write(
        market.join(".claude-plugin/marketplace.json"),
        json!({"name":"team","plugins":[{"name":"forced","source":"./forced"}]}).to_string(),
    )
    .unwrap();
    fs::write(
        config.join("settings.json"),
        json!({
            "disableAllHooks":true,
            "hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch user-hook"}]}]}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        managed.join("managed-settings.json"),
        json!({
            "permissions":{"deny":["Write"]},
            "strictPluginOnlyCustomization":["hooks"],
            "extraKnownMarketplaces":{"team":{"source":{"source":"directory","path":market}}},
            "enabledPlugins":{"forced@team":true},
            "hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch managed-hook"}]}]}
        })
        .to_string(),
    )
    .unwrap();
    let policy = crate::settings::managed::PluginPolicy::read(&managed).unwrap();
    let sources = InstructionSources::ALL;
    let settings = Settings::load_for_launch(
        cwd,
        Some(&config),
        sources,
        None,
        policy,
        crate::settings::LaunchMode {
            safe: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!settings.permissions.permits_tool("write"));
    let installed = Catalog::reconcile_managed_plugins(
        cwd,
        Some(&config),
        sources,
        &settings,
        &settings.permissions,
    )
    .await;
    assert!(installed.errors.is_empty(), "{:?}", installed.errors);
    fs::write(forced.join(".mcp.json"), "invalid MCP configuration").unwrap();
    let catalog = Catalog::discover(
        cwd,
        Some(&config),
        sources,
        &[],
        &settings,
        &settings.permissions,
        false,
    );
    assert!(catalog.errors.is_empty(), "{:?}", catalog.errors);
    assert_eq!(
        catalog
            .active
            .iter()
            .map(LocalPlugin::name)
            .collect::<Vec<_>>(),
        ["forced"]
    );
    assert!(catalog.active[0].mcp_servers().is_empty());
    let files = noa_code_tools::ContextFiles::new(cwd, &[], "skills")
        .with_plugins(catalog.active.clone().into());
    assert!(files.skills().next().is_none());
    settings.directories.set_plugin_hooks(&catalog.active, cwd);
    for hook in settings
        .directories
        .start_hooks(crate::sdk_hooks::StartSource::Startup)
    {
        hook.run(cwd, b"{}").await.unwrap();
    }
    assert!(cwd.join("managed-hook").is_file());
    assert!(cwd.join("forced-hook").is_file());
    assert!(!cwd.join("user-hook").exists());
}

#[tokio::test]
async fn managed_plugin_provisioning_caches_external_releases_and_tracks_dependents() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let workspace = fixture.path();
    let managed = workspace.join("policy");
    let config = workspace.join("config");
    let market = workspace.join("market");
    let origin = workspace.join("origin");
    fs::create_dir(&managed).unwrap();
    for (directory, name) in [
        (origin.clone(), "external"),
        (market.join("support"), "support"),
    ] {
        let manifest = directory.join(".claude-plugin");
        fs::create_dir_all(&manifest).unwrap();
        fs::write(
            manifest.join("plugin.json"),
            json!({"name":name,"version":"1.0.0","defaultEnabled":false}).to_string(),
        )
        .unwrap();
    }
    let git = |arguments: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&origin)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
            ])
            .args(arguments)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q", "--template="]);
    git(&["add", "."]);
    git(&["commit", "-qm", "Add fixture plugin"]);
    fs::create_dir_all(market.join(".claude-plugin")).unwrap();
    let manifest = market.join(".claude-plugin/marketplace.json");
    let mut marketplace = json!({"name":"team","plugins":[
        {"name":"external","source":{"source":"url","url":format!("file://{}", origin.display())},"dependencies":["support"]},
        {"name":"support","source":"./support"}
    ]});
    fs::write(&manifest, marketplace.to_string()).unwrap();
    let policy = managed.join("managed-settings.json");
    let configure =
        |states: Value| {
            fs::write(&policy, json!({
        "extraKnownMarketplaces":{"team":{"source":{"source":"directory","path":market}}},
        "enabledPlugins":states,
    }).to_string()).unwrap()
        };
    configure(json!({"external@team":true}));
    let settings = || {
        Settings::load_with_managed(
            workspace,
            Some(&config),
            InstructionSources::default(),
            None,
            &managed,
        )
        .unwrap()
    };
    let sync = || async {
        let settings = settings();
        Catalog::reconcile_managed_plugins(
            workspace,
            Some(&config),
            InstructionSources::default(),
            &settings,
            &settings.permissions,
        )
        .await
    };
    let discover = || {
        let settings = settings();
        Catalog::discover(
            workspace,
            Some(&config),
            InstructionSources::default(),
            &[],
            &settings,
            &settings.permissions,
            false,
        )
    };
    let first = sync().await;
    assert!(first.errors.is_empty());
    assert!(first.changed);
    let enabled = || {
        discover()
            .active
            .iter()
            .map(|plugin| plugin.name().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(enabled(), ["external", "support"]);
    let registry = config.join("plugins/installed_plugins.json");
    let original = fs::read(&registry).unwrap();
    let records: Value = serde_json::from_slice(&original).unwrap();
    for id in ["external@team", "support@team"] {
        assert_eq!(records["plugins"][id][0]["scope"], "managed");
        assert!(records["plugins"][id][0]["managedEnabledBy"]["external@team"].is_string());
    }
    assert!(!config.join("settings.json").exists());
    fs::rename(&origin, workspace.join("offline-origin")).unwrap();
    let cached = sync().await;
    assert!(cached.errors.is_empty());
    assert!(!cached.changed);
    assert_eq!(enabled(), ["external", "support"]);
    assert_eq!(fs::read(&registry).unwrap(), original);

    configure(json!({"external@team":true,"support@team":false}));
    assert!(sync().await.errors[0].contains("disabled by managed settings"));
    assert!(enabled().is_empty());
    configure(json!({"external@team":true}));
    marketplace["plugins"][0]
        .as_object_mut()
        .unwrap()
        .remove("dependencies");
    fs::write(&manifest, marketplace.to_string()).unwrap();
    assert!(sync().await.errors.is_empty());
    assert_eq!(enabled(), ["external"]);

    configure(json!({}));
    assert!(sync().await.errors.is_empty());
    assert!(enabled().is_empty());
}

#[tokio::test]
async fn marketplace_skill_grants_follow_the_live_policy_for_the_loaded_source() {
    let managed = noa_code_tools::tempdir().unwrap();
    let workspace = noa_code_tools::tempdir().unwrap();
    let config = noa_code_tools::tempdir().unwrap();
    let market = workspace.path().join("team");
    let replacement = workspace.path().join("replacement");
    let registered = workspace.path().join("registered");
    let plugin = market.join("sample");
    fs::create_dir_all(market.join(".claude-plugin")).unwrap();
    fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    fs::create_dir_all(plugin.join("skills/check")).unwrap();
    fs::create_dir(&replacement).unwrap();
    std::os::unix::fs::symlink(&market, &registered).unwrap();
    fs::write(
        market.join(".claude-plugin/marketplace.json"),
        r#"{"name":"team","owner":{"name":"Fixture"},"plugins":[{"name":"sample","source":"./sample"}]}"#,
    ).unwrap();
    fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"sample"}"#,
    )
    .unwrap();
    fs::write(
        plugin.join("skills/check/SKILL.md"),
        "---\ndescription: Fixture\nallowed-tools: Bash(printf marketplace-fixture)\n---\n!`printf marketplace-fixture`\n",
    ).unwrap();

    let policy = managed.path().join("managed-settings.json");
    let declaration = |path: &Path| {
        json!({
            "allowManagedPermissionRulesOnly":true,
            "extraKnownMarketplaces":{"team":{"source":{"source":"directory","path":path}}},
            "enabledPlugins":{"sample@team":true}
        })
    };
    fs::write(&policy, declaration(&registered).to_string()).unwrap();
    let sources = InstructionSources::ALL;
    let cwd = workspace.path();
    let config = config.path();
    let settings =
        Settings::load_with_managed(cwd, Some(config), sources, None, managed.path()).unwrap();
    let rules = settings.permissions.clone();
    rules
        .set_mode(Some(noa_code_tools::ClaudePermissionMode::Manual))
        .unwrap();
    let synced =
        Catalog::reconcile_managed_plugins(cwd, Some(config), sources, &settings, &rules).await;
    assert!(synced.errors.is_empty(), "{:?}", synced.errors);
    let catalog = Catalog::discover(cwd, Some(config), sources, &[], &settings, &rules, false);
    assert!(catalog.errors.is_empty(), "{:?}", catalog.errors);
    let files = noa_code_tools::ContextFiles::with_permission_rules(
        cwd,
        &[],
        Some("skills"),
        Some(config),
        rules.clone(),
    )
    .with_plugins(catalog.active.into());
    let (_, bash) = noa_code_tools::session_tools_with_file_feedback(
        noa_code_tools::PermissionMode::Full,
        |_| false,
        Default::default(),
        rules,
        None,
        None,
    );
    let context = noa_code_core::ToolContext {
        cwd: cwd.to_owned(),
    };
    let render = async || {
        let Some(noa_code_tools::SkillContent::Shell(shell)) =
            files.prepare_skill("sample:check", Some("")).unwrap()
        else {
            panic!("expected the installed marketplace skill");
        };
        shell
            .render(Some(&bash), false, &context, None, ("plugin", "user"))
            .await
    };
    assert!(render().await.is_ok());
    let _watch = settings
        .watch_config_changes(cwd, Some(config), sources, None)
        .unwrap();
    let wait_for = async |allowed| {
        tokio::time::timeout(std::time::Duration::from_secs(4), async {
            loop {
                match render().await {
                    Ok(_) if allowed => break,
                    Err(error) if !allowed => {
                        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
                        break;
                    }
                    _ => tokio::time::sleep(std::time::Duration::from_millis(15)).await,
                }
            }
        })
        .await
        .unwrap();
    };
    let policy_with = |allowlist: Value| {
        json!({
            "allowManagedPermissionRulesOnly":true,
            "strictKnownMarketplaces":allowlist,
            "enabledPlugins":{"sample@team":true}
        })
    };
    fs::write(
        &policy,
        policy_with(json!([
            {"source":"pathPattern","pathPattern":"team$"}
        ]))
        .to_string(),
    )
    .unwrap();
    wait_for(false).await;
    let exact = policy_with(json!([{"source":"directory","path":market}]));
    fs::write(&policy, exact.to_string()).unwrap();
    wait_for(true).await;
    let mut denied = exact.clone();
    denied["permissions"] = json!({"deny":["Bash(printf marketplace-fixture)"]});
    fs::write(&policy, denied.to_string()).unwrap();
    wait_for(false).await;
    fs::write(&policy, exact.to_string()).unwrap();
    wait_for(true).await;
    fs::write(&policy, declaration(&registered).to_string()).unwrap();
    wait_for(true).await;
    fs::remove_file(&registered).unwrap();
    std::os::unix::fs::symlink(&replacement, &registered).unwrap();
    let mut retargeted = declaration(&registered);
    retargeted["extraKnownMarketplaces"]["team"]["autoUpdate"] = json!(false);
    fs::write(&policy, retargeted.to_string()).unwrap();
    wait_for(false).await;
}
