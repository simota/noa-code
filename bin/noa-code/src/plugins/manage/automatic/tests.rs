use std::fs;
use std::path::Path;
use std::process::Command;

use noa_code_agent::InstructionSources;
use noa_code_tools::PermissionRules;

use super::official::OfficialMarketplaceAutoInstall;
use super::*;

fn git_commit(directory: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(directory)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn marketplace_updates_migrate_renames_and_keep_removed_or_deferred_releases() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let config = cwd.join("config");
    let market = cwd.join("market");
    let policy = cwd.join("policy");
    fs::create_dir(&config).unwrap();
    fs::create_dir(&policy).unwrap();
    let catalog = market.join(".claude-plugin/marketplace.json");
    fs::create_dir_all(catalog.parent().unwrap()).unwrap();
    for (name, version) in [
        ("old", "1.0.0"),
        ("retired", "1.0.0"),
        ("guarded", "1.0.0"),
        ("modern", "2.0.0"),
        ("latest", "3.0.0"),
    ] {
        let manifest = market.join(name).join(".claude-plugin/plugin.json");
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        fs::write(manifest, json!({"name":name,"version":version}).to_string()).unwrap();
    }
    let publish = |entries: Value, renames: Value| {
        fs::write(
            &catalog,
            json!({"name":"fixture-market","plugins":entries,"renames":renames}).to_string(),
        )
        .unwrap();
    };
    publish(
        json!([
            {"name":"old","source":"./old"},
            {"name":"retired","source":"./retired"},
            {"name":"guarded","source":"./guarded"}
        ]),
        json!({}),
    );
    let sources = InstructionSources {
        user: true,
        ..InstructionSources::default()
    };
    let rules = PermissionRules::default();
    let store = Store::new(cwd, Some(&config), sources, &rules);
    let load = || Settings::load_with_managed(cwd, Some(&config), sources, None, &policy).unwrap();
    let source = store
        .marketplace_source(&market)
        .map_err(|error| error.message)
        .unwrap();
    store
        .add_marketplace(&source, Some(WriteScope::User))
        .await
        .map_err(|error| error.message)
        .unwrap();
    for id in [
        "old@fixture-market",
        "retired@fixture-market",
        "guarded@fixture-market",
    ] {
        store
            .install_plugin(id, WriteScope::User)
            .await
            .map_err(|error| error.message)
            .unwrap();
    }
    store
        .change_scope(WriteScope::User, |settings| {
            settings.insert(
                "pluginConfigs".into(),
                json!({"old@fixture-market":{"options":{"label":"keep"}}}),
            );
            Ok(())
        })
        .unwrap();
    let before = store.installations().unwrap();
    let modern = market.join("modern");
    git_commit(&modern, &["init", "-q"]);
    git_commit(&modern, &["add", "."]);
    git_commit(&modern, &["commit", "-qm", "Modern release"]);
    let offers = json!([
        {"name":"modern","source":{"source":"url","url":format!("file://{}", modern.display())}},
        {"name":"latest","source":"./latest"},
        {"name":"restricted","source":{"source":"url","url":"https://unused.invalid/plugin.git"},
         "headersHelper":"must-not-run"}
    ]);
    let mut renames =
        json!({"old":"bridge","bridge":"modern","retired":null,"guarded":"restricted"});
    publish(offers.clone(), renames.clone());
    let disabled = store.auto_update_plugins(&load(), false).await.unwrap();
    assert!(disabled.notices.is_empty());
    assert_eq!(store.installations().unwrap(), before);
    store
        .set_session_auto_update("fixture-market", true, &load(), false)
        .unwrap();
    store
        .change_scope(WriteScope::User, |settings| {
            settings.insert(
                "env".into(),
                json!({
                    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC":"1",
                    "FORCE_AUTOUPDATE_PLUGINS":"1"
                }),
            );
            Ok(())
        })
        .unwrap();

    let report = store.auto_update_plugins(&load(), false).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(report.updated.is_empty(), "{:?}", report.updated);
    assert_eq!(
        report.notices,
        [
            "old@fixture-market: Renamed to \"modern\" in the \"fixture-market\" marketplace",
            "retired@fixture-market: Removed from the \"fixture-market\" marketplace",
        ]
    );
    let after = store.installations().unwrap();
    assert!(!after.contains_key("old@fixture-market"));
    assert!(!after.contains_key("restricted@fixture-market"));
    assert_eq!(after["modern@fixture-market"][0]["version"], "2.0.0");
    assert_eq!(
        after["retired@fixture-market"],
        before["retired@fixture-market"]
    );
    assert_eq!(
        after["guarded@fixture-market"],
        before["guarded@fixture-market"]
    );
    let settings = store.read_scope(WriteScope::User).unwrap();
    assert_eq!(
        settings["enabledPlugins"],
        json!({"modern@fixture-market":true,"guarded@fixture-market":true})
    );
    assert_eq!(
        settings["pluginConfigs"],
        json!({"modern@fixture-market":{"options":{"label":"keep"}}})
    );
    let repeated = store.auto_update_plugins(&load(), false).await.unwrap();
    assert!(repeated.notices.is_empty());
    assert!(repeated.errors.is_empty(), "{:?}", repeated.errors);
    assert_eq!(store.installations().unwrap(), after);

    renames["modern"] = json!("latest");
    publish(offers, renames);
    let panel = store
        .update_marketplace_from_panel("fixture-market", &load(), false)
        .await
        .unwrap();
    assert!(panel.errors.is_empty(), "{:?}", panel.errors);
    assert_eq!(panel.skipped, ["restricted@fixture-market"]);
    assert_eq!(
        panel.notices,
        ["modern@fixture-market: Renamed to \"latest\" in the \"fixture-market\" marketplace"]
    );
    let latest = store.installations().unwrap();
    assert_eq!(latest["latest@fixture-market"][0]["version"], "3.0.0");
    assert!(!latest.contains_key("modern@fixture-market"));
}

#[tokio::test]
async fn automatic_update_reuses_old_cache_and_skips_entries_with_header_helpers() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let config = cwd.join("config");
    let marketplace = cwd.join("market");
    let origin = cwd.join("origin");
    let managed = cwd.join("managed");
    fs::create_dir(&config).unwrap();
    fs::create_dir(&managed).unwrap();
    fs::create_dir_all(marketplace.join(".claude-plugin")).unwrap();
    fs::create_dir_all(origin.join(".claude-plugin")).unwrap();
    let manifest = origin.join(".claude-plugin/plugin.json");
    let market_manifest = marketplace.join(".claude-plugin/marketplace.json");
    let release = |version| {
        fs::write(
            &manifest,
            json!({"name":"fixture","version":version}).to_string(),
        )
        .unwrap();
        git_commit(&origin, &["add", "."]);
        git_commit(&origin, &["commit", "-qm", version]);
    };
    let catalog = |helper| {
        let source = json!({"source":"url","url":format!("file://{}", origin.display())});
        let mut protected = json!({"name":"protected","source":source});
        if helper {
            protected["headersHelper"] = json!("do-not-run");
        }
        fs::write(
            &market_manifest,
            json!({
                "name":"fixture-market",
                "plugins":[{"name":"demo","source":source}, protected],
            })
            .to_string(),
        )
        .unwrap();
    };
    let sources = InstructionSources {
        user: true,
        project: false,
        local: false,
    };
    let load = || Settings::load_with_managed(cwd, Some(&config), sources, None, &managed).unwrap();
    let rules = PermissionRules::default();
    let store = Store::new(cwd, Some(&config), sources, &rules);
    git_commit(&origin, &["init", "-q"]);
    release("1.0.0");
    catalog(false);
    let source = store
        .marketplace_source(&marketplace)
        .map_err(|error| error.message)
        .unwrap();
    store
        .add_marketplace(&source, Some(WriteScope::User))
        .await
        .map_err(|error| error.message)
        .unwrap();
    let demo = "demo@fixture-market";
    let protected = "protected@fixture-market";
    store
        .install_plugin(demo, WriteScope::User)
        .await
        .map_err(|error| error.message)
        .unwrap();
    store
        .install_plugin(protected, WriteScope::User)
        .await
        .map_err(|error| error.message)
        .unwrap();
    let before = store.installations().unwrap();
    let old = before[demo][0]["installPath"].as_str().unwrap();

    assert_eq!(
        store
            .session_auto_update("fixture-market", &load(), false)
            .unwrap(),
        Some(false)
    );
    store
        .set_session_auto_update("fixture-market", true, &load(), false)
        .unwrap();
    release("2.0.0");
    catalog(true);
    store
        .change_scope(WriteScope::User, |settings| {
            settings.insert("env".into(), json!({"DISABLE_AUTOUPDATER":"1"}));
            Ok(())
        })
        .unwrap();
    assert_eq!(
        store
            .session_auto_update("fixture-market", &load(), false)
            .unwrap(),
        None
    );
    assert!(
        store
            .auto_update_plugins(&load(), false)
            .await
            .unwrap()
            .updated
            .is_empty()
    );
    assert_eq!(store.installations().unwrap(), before);
    store
        .change_scope(WriteScope::User, |settings| {
            settings.get_mut("env").unwrap()["FORCE_AUTOUPDATE_PLUGINS"] = json!("1");
            Ok(())
        })
        .unwrap();
    assert_eq!(
        store
            .session_auto_update("fixture-market", &load(), false)
            .unwrap(),
        Some(true)
    );

    let settings_before = fs::read(config.join("settings.json")).unwrap();
    let personal: Value = serde_json::from_slice(&settings_before).unwrap();
    assert_eq!(
        personal["extraKnownMarketplaces"]["fixture-market"]["autoUpdate"],
        true
    );
    assert_eq!(
        store.catalog().unwrap()["fixture-market"]["autoUpdate"],
        true
    );

    let report = store.auto_update_plugins(&load(), false).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.updated, [demo]);
    let after = store.installations().unwrap();
    assert_eq!(after[demo][0]["version"], "2.0.0");
    assert_eq!(after[protected], before[protected]);
    assert_eq!(
        fs::read(config.join("settings.json")).unwrap(),
        settings_before
    );
    let old_manifest: Value = serde_json::from_slice(
        &fs::read(Path::new(old).join(".claude-plugin/plugin.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(old_manifest["version"], "1.0.0");
    let current = store.auto_update_plugins(&load(), false).await.unwrap();
    assert!(current.updated.is_empty());
    assert!(current.errors.is_empty());
    let panel = store
        .update_marketplace_from_panel("fixture-market", &load(), false)
        .await
        .unwrap();
    assert_eq!(panel.skipped, [protected]);
    assert!(panel.updated.is_empty());
    assert!(panel.errors.is_empty());

    fs::write(
        managed.join("managed-settings.json"),
        json!({
            "blockedMarketplaces":[{"source":"directory","path":marketplace}],
        })
        .to_string(),
    )
    .unwrap();
    release("3.0.0");
    let blocked = store.auto_update_plugins(&load(), false).await.unwrap();
    assert!(blocked.updated.is_empty());
    assert!(
        blocked.errors.iter().any(|error| error.contains("blocked")),
        "{:?}",
        blocked.errors
    );
    assert_eq!(store.installations().unwrap(), after);
}

#[test]
fn settings_preference_overrides_registry_and_defaults_only_for_official_sources() {
    let sample = noa_code_tools::tempdir().unwrap();
    let user = sample.path();
    let managed = user.join("managed");
    fs::create_dir(&managed).unwrap();
    fs::write(
        user.join("settings.json"),
        r#"{"extraKnownMarketplaces":{"sample":{"autoUpdate":false}}}"#,
    )
    .unwrap();
    let settings = Settings::load_with_managed(
        user,
        Some(user),
        InstructionSources {
            user: true,
            ..InstructionSources::default()
        },
        None,
        &managed,
    )
    .unwrap();
    let official =
        json!({"source":{"source":"github","repo":"anthropics/claude-plugins-official"}});
    assert!(marketplace_auto_updates(
        "claude-plugins-official",
        &official,
        &settings,
        false
    ));
    for name in [
        "knowledge-work-plugins",
        "first-party-plugins",
        "claude-tag-plugins",
    ] {
        assert!(
            !marketplace_auto_updates(name, &official, &settings, false),
            "{name}"
        );
    }
    assert!(!marketplace_auto_updates(
        "claude-plugins-official",
        &json!({
            "source":{"source":"github","repo":"third-party/claude-plugins-official"},
        }),
        &settings,
        false
    ));
    assert!(!marketplace_auto_updates(
        "sample",
        &json!({"autoUpdate":true}),
        &settings,
        false
    ));
    assert!(!marketplace_auto_updates(
        "claude-plugins-official",
        &json!({
            "source":{"source":"github","repo":"anthropics/claude-plugins-official"},
            "noaSeedDir":"/opt/claude-seed"
        }),
        &settings,
        false
    ));
}

#[tokio::test]
async fn official_marketplace_autoinstall_disable_skips_permanently_until_manual_add() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let config = cwd.join("config");
    let market = cwd.join("official-market");
    std::fs::create_dir_all(market.join(".claude-plugin")).unwrap();
    std::fs::write(
        market.join(".claude-plugin/marketplace.json"),
        r#"{"name":"claude-plugins-official","owner":{"name":"Anthropic"},"plugins":[]}"#,
    )
    .unwrap();
    let rules = noa_code_tools::PermissionRules::default();
    let load = |disable: bool| {
        let env = if disable {
            json!({"CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL":"1"})
        } else {
            json!({})
        };
        Settings::load_with_policy(
            cwd,
            Some(&config),
            noa_code_agent::InstructionSources::ALL,
            Some((
                std::ffi::OsString::new(),
                json!({"env": env}).as_object().unwrap().clone(),
            )),
            crate::settings::managed::PluginPolicy::default(),
        )
        .unwrap()
    };
    let local_source = json!({"source":"directory","path":market.to_string_lossy()});

    let disabled = load(true);
    let first = Store::new(
        cwd,
        Some(&config),
        noa_code_agent::InstructionSources::ALL,
        &rules,
    )
    .reconcile_official_marketplace_autoinstall(&disabled, Some(local_source.clone()))
    .await;
    assert_eq!(first, OfficialMarketplaceAutoInstall::SkippedPermanently);

    let enabled_later = load(false);
    let second = Store::new(
        cwd,
        Some(&config),
        noa_code_agent::InstructionSources::ALL,
        &rules,
    )
    .reconcile_official_marketplace_autoinstall(&enabled_later, Some(local_source.clone()))
    .await;
    assert_eq!(second, OfficialMarketplaceAutoInstall::PreviouslySkipped);
    assert!(
        Store::new(
            cwd,
            Some(&config),
            noa_code_agent::InstructionSources::ALL,
            &rules
        )
        .marketplace_names()
        .unwrap()
        .is_empty()
    );

    let fresh_config = cwd.join("fresh-config");
    let fresh = Settings::load_with_policy(
        cwd,
        Some(&fresh_config),
        noa_code_agent::InstructionSources::ALL,
        None,
        crate::settings::managed::PluginPolicy::default(),
    )
    .unwrap();
    let installed = Store::new(
        cwd,
        Some(&fresh_config),
        noa_code_agent::InstructionSources::ALL,
        &rules,
    )
    .reconcile_official_marketplace_autoinstall(&fresh, Some(local_source))
    .await;
    assert_eq!(installed, OfficialMarketplaceAutoInstall::Registered);
    assert_eq!(
        Store::new(
            cwd,
            Some(&fresh_config),
            noa_code_agent::InstructionSources::ALL,
            &rules,
        )
        .marketplace_names()
        .unwrap(),
        vec!["claude-plugins-official"]
    );
}
