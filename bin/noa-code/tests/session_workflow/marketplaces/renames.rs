use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::run_on_terminal;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Stdio};

#[test]
fn startup_defers_plugin_renames_when_local_settings_are_tracked() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let market = workspace.path("market");
    std::fs::create_dir_all(project.join(".claude")).unwrap();
    std::fs::create_dir_all(market.join(".claude-plugin")).unwrap();
    let local = project.join(".claude/settings.local.json");
    std::fs::write(&local, "{}").unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "-f", ".claude/settings.local.json"],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&project)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let manifest = market.join(".claude-plugin/marketplace.json");
    let mut catalog = json!({"name":"fixture","owner":{"name":"Fixture"},"plugins":[]});
    std::fs::write(&manifest, catalog.to_string()).unwrap();
    let run = |args: &[&str]| {
        let output = noa_code_command(None, None)
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", workspace.path("registry"))
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("XDG_STATE_HOME", workspace.path("state"))
            .arg("--trust-project-instructions")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        text(&output).1
    };
    run(&["plugin", "marketplace", "add", market.to_str().unwrap()]);
    catalog["renames"] = json!({"first": null, "second": null});
    std::fs::write(&manifest, catalog.to_string()).unwrap();
    let manual = run(&["plugin", "list", "--json"]);
    assert!(
        manual.contains("local settings are tracked by Git"),
        "{manual}"
    );
    let startup = run(&["-p", "--no-session-persistence", "/status"]);
    assert!(!startup.contains("Cannot migrate plugin"), "{startup}");
    assert_eq!(std::fs::read_to_string(local).unwrap(), "{}");
}

#[test]
fn plugin_marketplace_renames_migrate_installs_and_settings_and_retry_after_failed_writes() {
    let workspace = Workspace::new();
    let market = workspace.path("market");
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let project = workspace.path("project");
    let manifest = market.join(".claude-plugin/marketplace.json");
    let write = |path: &Path, value: &Value| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    };
    let read =
        |path: &Path| serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    let catalog = |names: &[&str], renames: Value| {
        let offers: Vec<_> = names
            .iter()
            .map(|name| json!({"name":name,"source":format!("./{name}")}))
            .collect();
        write(
            &manifest,
            &json!({"name":"fixture","owner":{"name":"Fixture"},
            "plugins":offers,"renames":renames}),
        );
    };
    for (name, version) in [("old", "1.0.0"), ("new", "2.0.0"), ("retired", "1.0.0")] {
        write(
            &market.join(name).join(".claude-plugin/plugin.json"),
            &json!({
                "name":name,"version":version,"commands":{"check":{"content":"Run the fixture."}},
                "hooks":{"UserPromptExpansion":[{"matcher":format!("^{name}:check$"),"hooks":[
                    {"type":"command","command":format!("printf {name} > used-renamed-plugin; exit 2")}
                ]}]}
            }),
        );
    }
    catalog(&["old", "retired"], json!({}));
    let invoke = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .arg("--trust-project-instructions")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let run = |args: &[&str]| {
        let output = invoke(args);
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
        output
    };
    run(&["plugin", "marketplace", "add", market.to_str().unwrap()]);
    run(&["plugin", "install", "old@fixture"]);
    run(&["plugin", "install", "old@fixture", "--scope", "local"]);
    run(&["plugin", "install", "retired@fixture", "--scope", "project"]);
    let user = config.join("settings.json");
    let local = project.join(".claude/settings.local.json");
    let shared = project.join(".claude/settings.json");
    let mut user_before = read(&user);
    user_before["pluginConfigs"] = json!({"old@fixture":{"options":{"label":"original"}}});
    write(&user, &user_before);
    let mut local_before = read(&local);
    local_before["pluginConfigs"] = json!({
        "old@fixture":{"options":{"label":"old local"}},
        "new@fixture":{"options":{"label":"already configured"}}
    });
    write(&local, &local_before);
    let mut shared_before = read(&shared);
    shared_before["pluginConfigs"] = json!({"retired@fixture":{"options":{"label":"retired"}}});
    write(&shared, &shared_before);
    let old_data = registry.join("data/old-fixture");
    std::fs::create_dir_all(&old_data).unwrap();
    std::fs::write(old_data.join("history.txt"), "preserved").unwrap();

    let installed = registry.join("installed_plugins.json");
    let before = read(&installed);
    catalog(
        &["new", "retired"],
        json!({"old":"intermediate","intermediate":"new"}),
    );
    let lock = registry.join(".noa-code-settings.lock");
    std::fs::remove_file(&lock).unwrap();
    std::fs::create_dir(&lock).unwrap();
    let failed = run(&["plugin", "list", "--json"]);
    assert!(
        text(&failed).1.contains("Cannot migrate plugin"),
        "{:?}",
        text(&failed)
    );
    assert_eq!(read(&user), user_before);
    assert_eq!(read(&local), local_before);
    assert_eq!(read(&installed), before);
    std::fs::remove_dir(&lock).unwrap();

    catalog(
        &["new"],
        json!({"old":"intermediate","intermediate":"new","retired":null}),
    );
    let first = run(&["-p", "--no-session-persistence", "/new:check"]);
    assert!(
        text(&first).1.contains("Renamed to \"new\""),
        "{:?}",
        text(&first)
    );
    assert!(
        text(&first)
            .1
            .contains("Removed from the \"fixture\" marketplace"),
        "{:?}",
        text(&first)
    );
    assert_eq!(
        std::fs::read_to_string(project.join("used-renamed-plugin")).unwrap(),
        "new"
    );
    let state = read(&installed);
    assert!(state["plugins"].get("old@fixture").is_none(), "{state}");
    let renamed = state["plugins"]["new@fixture"].as_array().unwrap();
    assert_eq!(renamed.len(), 2);
    assert_eq!(renamed[0]["version"], "2.0.0");
    assert_eq!(renamed[0]["installPath"], json!(market.join("new")));
    assert_eq!(renamed[0]["scope"], "user");
    assert_eq!(renamed[1]["scope"], "local");
    assert_eq!(read(&user)["enabledPlugins"], json!({"new@fixture":true}));
    assert_eq!(read(&local)["enabledPlugins"], json!({"new@fixture":true}));
    assert_eq!(
        read(&user)["pluginConfigs"],
        json!({"new@fixture":{"options":{"label":"original"}}})
    );
    assert_eq!(
        read(&local)["pluginConfigs"],
        json!({"new@fixture":{"options":{"label":"already configured"}}})
    );
    assert_eq!(read(&shared)["enabledPlugins"], json!({}));
    assert_eq!(read(&shared)["pluginConfigs"], json!({}));
    assert_eq!(
        state["plugins"]["retired@fixture"],
        before["plugins"]["retired@fixture"]
    );
    assert_eq!(
        std::fs::read_to_string(old_data.join("history.txt")).unwrap(),
        "preserved"
    );
    let repeated = run(&["plugin", "list", "--json"]);
    assert!(!text(&repeated).1.contains("Renamed to"));
    assert!(!text(&repeated).1.contains("Removed from the"));
}

#[test]
fn plugin_marketplace_force_removes_deleted_installations_on_session_start() {
    let workspace = Workspace::new();
    let market = workspace.path("market");
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let project = workspace.path("project");
    let other = workspace.path("other");
    for dir in [&project, &other] {
        std::fs::create_dir_all(dir).unwrap();
        let output = Command::new("git")
            .current_dir(dir)
            .args(["init", "-q"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
    }
    let write = |path: &Path, value: &Value| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    };
    let read =
        |path: &Path| serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap();
    let manifest = market.join(".claude-plugin/marketplace.json");
    let catalog = |name: &str, force: bool, names: &[&str], renames: Value| {
        let offers: Vec<_> = names
            .iter()
            .map(|name| json!({"name":name,"source":format!("./{name}")}))
            .collect();
        write(
            &manifest,
            &json!({"name":name,"owner":{"name":"Fixture"},"plugins":offers,
                "forceRemoveDeletedPlugins":force,"renames":renames}),
        );
    };
    for name in ["deleted", "retired", "old", "new", "managed", "kept"] {
        write(
            &market.join(name).join(".claude-plugin/plugin.json"),
            &json!({"name":name,"version":"1.0.0"}),
        );
    }
    write(
        &project.join(".claude/settings.json"),
        &json!({"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command",
            "command":"printf stopped >&2; exit 2"}]}]}}),
    );
    let command = |dir: &Path| {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(dir)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .arg("--trust-project-instructions");
        command
    };
    let run = |dir: &Path, args: &[&str]| {
        let output = command(dir)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
        text(&output)
    };
    let start = ["-p", "--no-session-persistence", "fixture"];
    let list = ["plugin", "list", "--json"];
    catalog(
        "fixture",
        false,
        &["deleted", "retired", "old", "managed", "kept"],
        json!({}),
    );
    run(
        &project,
        &["plugin", "marketplace", "add", market.to_str().unwrap()],
    );
    for name in ["deleted", "retired", "old", "managed", "kept"] {
        run(&project, &["plugin", "install", &format!("{name}@fixture")]);
    }
    run(
        &project,
        &["plugin", "install", "deleted@fixture", "--scope", "project"],
    );
    run(
        &project,
        &["plugin", "install", "deleted@fixture", "--scope", "local"],
    );
    run(
        &other,
        &["plugin", "install", "deleted@fixture", "--scope", "local"],
    );
    let path = registry.join("installed_plugins.json");
    let mut initial = read(&path);
    initial["plugins"]["managed@fixture"][0]["scope"] = json!("managed");
    write(&path, &initial);
    for name in ["deleted", "retired", "old", "managed"] {
        let dir = registry.join("data").join(format!("{name}-fixture"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("saved.txt"), name).unwrap();
    }
    let enabled_path = config.join("settings.json");
    let user = read(&enabled_path);
    catalog("fixture", false, &["kept"], json!({}));
    run(&project, &start);
    assert_eq!(read(&path), initial);
    catalog("unexpected", true, &["kept"], json!({}));
    run(&project, &start);
    assert_eq!(read(&path), initial);
    catalog("fixture", true, &["kept"], json!({}));
    run(&project, &list);
    assert_eq!(read(&path), initial);

    let lock = registry.join(".noa-code-settings.lock");
    std::fs::remove_file(&lock).unwrap();
    std::fs::create_dir(&lock).unwrap();
    let (_, failure) = run(&project, &start);
    assert!(
        failure.contains("Cannot automatically uninstall"),
        "{failure}"
    );
    assert_eq!(read(&path), initial);
    assert_eq!(read(&enabled_path), user);
    std::fs::remove_dir(&lock).unwrap();

    catalog(
        "fixture",
        true,
        &["new", "kept"],
        json!({"retired":null,"old":"new"}),
    );
    let (_, notices) = run(&project, &start);
    for name in ["deleted", "retired"] {
        assert!(
            notices.contains(&format!("{name}@fixture: Uninstalled")),
            "{notices}"
        );
    }
    let plugins = read(&path)["plugins"].clone();
    let last_install = initial["plugins"]["deleted@fixture"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(plugins["deleted@fixture"], json!([last_install]));
    assert!(plugins.get("retired@fixture").is_none(), "{plugins}");
    assert!(plugins.get("old@fixture").is_none(), "{plugins}");
    assert_eq!(
        plugins["new@fixture"][0]["installPath"],
        json!(market.join("new"))
    );
    assert_eq!(
        plugins["managed@fixture"],
        initial["plugins"]["managed@fixture"]
    );
    assert_eq!(plugins["kept@fixture"], initial["plugins"]["kept@fixture"]);
    for settings in [
        enabled_path,
        project.join(".claude/settings.json"),
        project.join(".claude/settings.local.json"),
    ] {
        assert!(
            read(&settings)["enabledPlugins"]
                .get("deleted@fixture")
                .is_none()
        );
    }
    assert_eq!(
        read(&other.join(".claude/settings.local.json"))["enabledPlugins"]["deleted@fixture"],
        true
    );
    assert!(!registry.join("data/retired-fixture").exists());
    for name in ["deleted", "old", "managed"] {
        let saved = registry
            .join("data")
            .join(format!("{name}-fixture/saved.txt"));
        assert_eq!(std::fs::read_to_string(saved).unwrap(), name);
    }
    let (_, repeated) = run(&project, &start);
    assert!(!repeated.contains("Uninstalled"), "{repeated}");
    let terminal = run_on_terminal(
        command(&other),
        &["--plain"],
        "/plugin\n/next\n1\n1\n\n/exit\n",
    );
    let (stdout, stderr) = text(&terminal);
    assert!(terminal.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Needs attention"), "{stdout}");
    assert!(
        stdout.contains("1. deleted@fixture · Uninstalled by marketplace"),
        "{stdout}"
    );
    assert!(stdout.contains("requested automatic uninstall"), "{stdout}");
    assert!(!registry.join("data/deleted-fixture").exists());
    assert!(read(&path)["plugins"].get("deleted@fixture").is_none());
}

#[test]
fn plugin_marketplace_validation_rejects_invalid_rename_chains() {
    let workspace = Workspace::new();
    let file = workspace.path(".claude-plugin/marketplace.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        json!({"name":"fixture","owner":{"name":"Fixture"},
        "plugins":[{"name":"new","source":"./new"}],
        "forceRemoveDeletedPlugins":"true",
        "renames":{"one":"two","two":"one","missing":"unknown","malformed":["new"],
                   "invalid":"not/name","resolved":"new","retired":null}})
        .to_string(),
    )
    .unwrap();
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .args(["plugin", "validate", ".", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let errors: std::collections::BTreeMap<_, _> = report["manifest"]["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["path"].as_str().unwrap(),
                item["message"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(errors.len(), 6, "{errors:?}");
    assert!(errors["forceRemoveDeletedPlugins"].contains("expected boolean"));
    assert!(errors["renames.one"].contains("cycle"));
    assert!(errors["renames.two"].contains("cycle"));
    assert!(errors["renames.missing"].contains("target-missing"));
    assert!(errors["renames.malformed"].contains("expected string"));
    assert!(errors["renames.invalid"].contains("not a valid plugin name"));
}

#[test]
fn plugin_marketplace_bare_sources_resolve_from_plugin_root() {
    let workspace = Workspace::new();
    let market = workspace.path("market");
    let plugin = market.join("packages/format.v2");
    let registry = workspace.path("registry");
    let manifest = market.join(".claude-plugin/marketplace.json");
    for path in [
        ".claude-plugin",
        "packages/format.v2/.claude-plugin",
        "explicit/.claude-plugin",
    ] {
        std::fs::create_dir_all(market.join(path)).unwrap();
    }
    let write_catalog =
        |parent: &str, entries| {
            std::fs::write(
            &manifest,
            json!({"name":"fixture","description":"Marketplace fixture","owner":{"name":"Fixture"},
                "metadata":{"pluginRoot":parent},"plugins":entries}).to_string(),
        ).unwrap();
        };
    let entries = json!([
        {"name":"formatter","source":"format.v2"},
        {"name":"explicit","source":"./explicit"}
    ]);
    write_catalog("packages//", &entries);
    let plugin_manifest = plugin.join(".claude-plugin/plugin.json");
    let definition = json!({
        "name":"formatter",
        "version":"2.0.0",
        "description":"Formats the workspace.",
        "author":{"name":"Fixture"},
        "commands":{"run":{"content":"Format the files."}},
        "hooks":{"UserPromptExpansion":[{"matcher":"^formatter:run$","hooks":[
            {"type":"command","command":"printf ran > used-bare-plugin; exit 2"}
        ]}]}
    });
    std::fs::write(&plugin_manifest, definition.to_string()).unwrap();
    std::fs::write(
        market.join("explicit/.claude-plugin/plugin.json"),
        r#"{"name":"explicit","version":"1.0.0","description":"Explicit source","author":{"name":"Fixture"}}"#,
    ).unwrap();
    let invoke = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let run = |args: &[&str]| {
        let result = invoke(args);
        assert!(result.status.success(), "{args:?} {:?}", text(&result));
        result.stdout
    };
    let json_output = |args: &[&str]| serde_json::from_slice::<Value>(&run(args)).unwrap();
    let market_arg = market.to_str().unwrap();
    run(&["plugin", "validate", market_arg, "--strict"]);
    let mut malformed = definition.clone();
    malformed["version"] = json!(2);
    std::fs::write(&plugin_manifest, malformed.to_string()).unwrap();
    let result = invoke(&["plugin", "validate", market_arg, "--json"]);
    assert_eq!(result.status.code(), Some(1), "{:?}", text(&result));
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        report["manifest"]["errors"][0]["path"],
        "plugins[0] plugin.json → version"
    );
    std::fs::write(&plugin_manifest, definition.to_string()).unwrap();

    run(&["plugin", "marketplace", "add", market_arg]);
    let available = json_output(&["plugin", "list", "--available", "--json"]);
    assert_eq!(available["available"][0]["source"], "./packages/format.v2");
    assert_eq!(
        available["available"][0]["description"],
        "Formats the workspace."
    );
    assert_eq!(available["available"][1]["source"], "./explicit");
    run(&["plugin", "install", "formatter@fixture"]);
    let installed = json_output(&["plugin", "list", "--json"]);
    assert_eq!(installed[0]["readFromFolder"], json!(plugin));
    assert_eq!(installed[0]["version"], "2.0.0");
    run(&["-p", "--no-session-persistence", "/formatter:run"]);
    assert_eq!(
        std::fs::read_to_string(workspace.path("used-bare-plugin")).unwrap(),
        "ran"
    );

    write_catalog("../outside", &entries);
    let invalid = json_output(&["plugin", "list", "--json"]);
    let error = invalid[0]["errors"][0].as_str().unwrap();
    assert!(error.contains("metadata.pluginRoot"), "{error}");
    run(&["plugin", "install", "explicit@fixture"]);

    let outside = workspace.path("outside");
    std::fs::create_dir_all(outside.join("format.v2")).unwrap();
    std::os::unix::fs::symlink(&outside, market.join("linked")).unwrap();
    write_catalog("./linked", &entries);
    let rejected = invoke(&["plugin", "update", "formatter@fixture"]);
    assert_eq!(rejected.status.code(), Some(1), "{:?}", text(&rejected));
    assert!(
        text(&rejected).1.contains("inside its marketplace"),
        "{:?}",
        text(&rejected)
    );
}
