use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Stdio;

#[test]
fn plugin_dependency_graph_installs_at_the_requested_scope_and_checks_active_plugins() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let market = workspace.path("market");
    for directory in [&project, &config, &market.join(".claude-plugin")] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let root = json!({
        "name":"app","version":"1.0.0","dependencies":["common"],
        "commands":{"check":{"content":"Fixture dependency check."}},
        "hooks":{"UserPromptExpansion":[{"matcher":"^app:check$","hooks":[
            {"type":"command","command":"printf 'loaded' > dependency-check; exit 2"}
        ]}]}
    });
    for (name, manifest) in [
        ("app", root),
        (
            "lib",
            json!({"name":"lib","version":"1.0.0","dependencies":[{"name":"common","version":"=1.0.0"}]}),
        ),
        (
            "common",
            json!({"name":"common","version":"1.0.0","defaultEnabled":false}),
        ),
    ] {
        let directory = market.join(name).join(".claude-plugin");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("plugin.json"), manifest.to_string()).unwrap();
    }
    std::fs::write(
        market.join(".claude-plugin/marketplace.json"),
        json!({"name":"example","owner":{"name":"Fixture"},"plugins":[
            {"name":"app","source":"./app","dependencies":["lib"]},
            {"name":"lib","source":"./lib"},
            {"name":"common","source":"./common"}
        ]})
        .to_string(),
    )
    .unwrap();
    let invoke = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let run = |args: &[&str]| {
        let output = invoke(args);
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let read =
        |file: &Path| serde_json::from_slice::<Value>(&std::fs::read(file).unwrap()).unwrap();
    let records = || read(&registry.join("installed_plugins.json"))["plugins"].clone();
    run(&[
        "plugin",
        "marketplace",
        "add",
        market.to_str().unwrap(),
        "--json",
    ]);
    run(&["plugin", "install", "lib@example", "--json"]);
    let added = run(&[
        "plugin",
        "install",
        "app@example",
        "--scope",
        "project",
        "--json",
    ]);
    assert!(
        added["message"]
            .as_str()
            .unwrap()
            .ends_with("(+ 2 dependencies: lib, common)")
    );
    let saved = records();
    assert_eq!(saved["app@example"][0]["scope"], "project");
    assert_eq!(saved["lib@example"][0]["scope"], "user");
    assert_eq!(saved["lib@example"][0]["auto"], Value::Null);
    assert_eq!(saved["lib@example"][1]["scope"], "project");
    assert_eq!(saved["lib@example"][1]["auto"], true);
    assert_eq!(saved["common@example"][1]["auto"], true);
    let settings = read(&project.join(".claude/settings.json"));
    assert_eq!(
        settings["enabledPlugins"],
        json!({"app@example":true,"lib@example":true,"common@example":true})
    );
    invoke(&["-p", "--no-session-persistence", "/app:check"]);
    let marker = project.join("dependency-check");
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "loaded");
    std::fs::remove_file(&marker).unwrap();
    let blocked = invoke(&[
        "plugin",
        "disable",
        "lib@example",
        "--scope",
        "project",
        "--json",
    ]);
    assert!(!blocked.status.success(), "{:?}", text(&blocked));
    let reason: Value = serde_json::from_slice(&blocked.stdout).unwrap();
    assert_eq!(reason["failureCode"], "required_by_dependents");
    assert_eq!(reason["reverseDependents"], json!(["app"]));
    assert_eq!(reason["disableFirst"], json!(["app@example"]));
    let settings_file = project.join(".claude/settings.json");
    let mut edited = read(&settings_file);
    edited["enabledPlugins"]["lib@example"] = json!(false);
    std::fs::write(settings_file, edited.to_string()).unwrap();
    let list = run(&["plugin", "list", "--json"]);
    let app = list
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "app@example")
        .unwrap();
    assert!(app["errors"][0].as_str().unwrap().contains("is disabled"));
    invoke(&["-p", "--no-session-persistence", "/app:check"]);
    assert!(!marker.exists());
    run(&[
        "plugin",
        "install",
        "app@example",
        "--scope",
        "project",
        "--json",
    ]);
    assert_eq!(records(), saved);
    let repeated = run(&[
        "plugin",
        "install",
        "app@example",
        "--scope",
        "project",
        "--json",
    ]);
    assert!(
        !repeated["message"]
            .as_str()
            .unwrap()
            .contains("dependencies")
    );
    assert_eq!(records(), saved);
    run(&[
        "plugin",
        "install",
        "lib@example",
        "--scope",
        "project",
        "--json",
    ]);
    assert_eq!(records()["lib@example"][1]["auto"], Value::Null);
}

#[test]
fn plugin_enable_applies_transitive_dependencies_in_one_scope() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let market = workspace.path("market");
    for directory in [&project, &config, &market.join(".claude-plugin")] {
        std::fs::create_dir_all(directory).unwrap();
    }
    for (name, dependencies) in [
        ("app", json!(["lib"])),
        ("lib", json!([{"name":"common","version":"=1.0.0"}])),
        ("common", json!([])),
        ("extra", json!([])),
    ] {
        let dir = market.join(name).join(".claude-plugin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("plugin.json"),
            json!({"name":name,"version":"1.0.0","dependencies":dependencies}).to_string(),
        )
        .unwrap();
    }
    std::fs::write(
        market.join(".claude-plugin/marketplace.json"),
        json!({"name":"example","owner":{"name":"Fixture"},"plugins":[
            {"name":"app","source":"./app","dependencies":["extra"]},
            {"name":"lib","source":"./lib"},
            {"name":"common","source":"./common"},
            {"name":"extra","source":"./extra"}
        ]})
        .to_string(),
    )
    .unwrap();
    let invoke = |args: &[&str], expected: i32| {
        let output = noa_code_command(None, None)
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .arg("plugin")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(expected),
            "{args:?} {:?}",
            text(&output)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    invoke(&["marketplace", "add", market.to_str().unwrap()], 0);
    invoke(&["install", "app", "-s", "project"], 0);
    let config_file = project.join(".claude/settings.json");
    let local_file = project.join(".claude/settings.local.json");
    let installs = registry.join("installed_plugins.json");
    let bytes = || std::fs::read(&config_file).unwrap();
    let installed = std::fs::read(&installs).unwrap();
    let all_disabled = json!({
        "enabledPlugins":{
            "app@example":false,"lib@example":false,"common@example":false,"extra@example":false
        }
    });
    std::fs::write(&config_file, all_disabled.to_string()).unwrap();
    let enabled = invoke(&["enable", "app"], 0);
    assert_eq!(enabled["scope"], "project");
    assert!(
        enabled["message"]
            .as_str()
            .unwrap()
            .ends_with("(also enabled 3 dependencies: extra, lib, common)")
    );
    let settings: Value = serde_json::from_slice(&bytes()).unwrap();
    assert_eq!(
        settings["enabledPlugins"],
        json!({"app@example":true,"lib@example":true,"common@example":true,"extra@example":true})
    );
    assert_eq!(
        invoke(&["enable", "app"], 1)["failureCode"],
        "already_in_goal_state"
    );
    assert_eq!(std::fs::read(&installs).unwrap(), installed);

    std::fs::write(&config_file, all_disabled.to_string()).unwrap();
    std::fs::write(
        &local_file,
        json!({"enabledPlugins":{"common@example":false}}).to_string(),
    )
    .unwrap();
    let before = bytes();
    let failed = invoke(&["enable", "app"], 1);
    assert_eq!(failed["failureCode"], "dependency_disabled");
    assert_eq!(failed["dependencies"], json!(["common@example"]));
    assert!(
        failed["message"]
            .as_str()
            .unwrap()
            .contains("--scope local")
    );
    assert_eq!(bytes(), before);
    assert_eq!(
        invoke(&["enable", "app", "-s", "local"], 0)["scope"],
        "local"
    );
    let local: Value = serde_json::from_slice(&std::fs::read(&local_file).unwrap()).unwrap();
    assert_eq!(local["enabledPlugins"], settings["enabledPlugins"]);
    assert_eq!(bytes(), before);
    assert_eq!(std::fs::read(&installs).unwrap(), installed);

    std::fs::remove_file(local_file).unwrap();
    invoke(&["uninstall", "common", "-s", "project"], 0);
    invoke(&["uninstall", "extra", "-s", "project"], 0);
    let before = bytes();
    let missing = invoke(&["enable", "app"], 1);
    assert_eq!(missing["failureCode"], "dependency_missing");
    assert_eq!(
        missing["dependencies"],
        json!(["extra@example", "common@example"])
    );
    let message = missing["message"].as_str().unwrap();
    assert!(message.contains("noa-code plugin install extra@example"));
    assert!(message.contains("noa-code plugin install common@example"));
    assert_eq!(bytes(), before);
}

#[test]
fn plugin_disable_all_changes_only_effective_writable_settings() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let project_settings = project.join(".claude/settings.json");
    let local_settings = project.join(".claude/settings.local.json");
    let user_settings = config.join("settings.json");
    let installs = registry.join("installed_plugins.json");
    let save = |path: &Path, value: Value| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    };
    let read =
        |path: &Path| -> Value { serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap() };
    save(
        &project_settings,
        json!({"enabledPlugins":{"app@example":true,"lib@example":true},"model":"sonnet"}),
    );
    save(
        &local_settings,
        json!({"enabledPlugins":{"standalone@example":true,"lib@example":false}}),
    );
    save(
        &user_settings,
        json!({"enabledPlugins":{"app@example":true,"mine@example":true,"org@example":true}}),
    );
    save(
        &installs,
        json!({"version":2,"plugins":{"org@example":[{
            "scope":"managed","version":"1.0.0","installPath":workspace.path("managed-plugin")
        }]}}),
    );
    let invoke = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .args(["plugin", "disable", "--json"])
            .args(args)
            .output()
            .unwrap()
    };
    for (args, message) in [
        (&[][..], "Please specify a plugin name or use --all"),
        (
            &["app", "--all"][..],
            "--all can't be used with a plugin name",
        ),
        (
            &["--all", "-s", "project"][..],
            "Cannot use --scope with --all",
        ),
    ] {
        let output = invoke(args);
        assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
        assert!(String::from_utf8_lossy(&output.stderr).contains(message));
    }
    let all_settings =
        || [&local_settings, &project_settings, &user_settings].map(|path| read(path));
    let before = all_settings();
    let lock = config.join(".noa-code-settings.lock");
    std::fs::create_dir(&lock).unwrap();
    let failed = invoke(&["--all"]);
    assert_eq!(failed.status.code(), Some(1), "{:?}", text(&failed));
    assert_eq!(all_settings(), before);
    std::fs::remove_dir(lock).unwrap();

    let saved_registry = std::fs::read(&installs).unwrap();
    let output = invoke(&["-a"]);
    assert!(output.status.success(), "{:?}", text(&output));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        result,
        json!({"command":"disable","outcome":"ok","all":true,"message":"Disabled 4 plugins"})
    );
    assert_eq!(
        read(&project_settings),
        json!({"enabledPlugins":{"app@example":false,"lib@example":true},"model":"sonnet"})
    );
    assert_eq!(
        read(&local_settings)["enabledPlugins"],
        json!({"standalone@example":false,"lib@example":false})
    );
    assert_eq!(
        read(&user_settings)["enabledPlugins"],
        json!({"app@example":true,"mine@example":false,"org@example":false})
    );
    assert_eq!(std::fs::read(&installs).unwrap(), saved_registry);
    let repeated = invoke(&["--all"]);
    assert!(repeated.status.success(), "{:?}", text(&repeated));
    let result: Value = serde_json::from_slice(&repeated.stdout).unwrap();
    assert_eq!(result["message"], "No enabled plugins to disable");
}
