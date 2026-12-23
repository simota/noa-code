use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Stdio;

#[test]
fn installed_plugins_can_be_added_enabled_and_disabled_across_cli_invocations() {
    let workspace = Workspace::new();
    let work = workspace.path("project");
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let marketplace = workspace.path("market");
    let plugin = marketplace.join("plugins/local");
    for directory in [
        &work,
        &config,
        &marketplace.join(".claude-plugin"),
        &plugin.join(".claude-plugin"),
    ] {
        std::fs::create_dir_all(directory).unwrap();
    }
    std::fs::write(config.join("settings.json"), r#"{"model":"sonnet"}"#).unwrap();
    std::fs::write(
        marketplace.join(".claude-plugin/marketplace.json"),
        r#"{"name":"examples","owner":{"name":"Fixture"},"plugins":[{"name":"entry","source":"./plugins/local"}]}"#,
    ).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"examples","version":"1.2.3","commands":{"check":{"content":"Check examples."}},
        "hooks":{"UserPromptExpansion":[{"matcher":"^examples:check$","hooks":[{"type":"command",
        "command":"printf 'active' > used-plugin; exit 2"}]}]}}"#,
    )
    .unwrap();
    let run = |args: &[&str]| {
        let output = noa_code_command(None, None)
            .current_dir(&work)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        output.stdout
    };
    let action = |args: &[&str]| serde_json::from_slice::<Value>(&run(args)).unwrap();
    let market = marketplace.to_str().unwrap();
    assert_eq!(
        action(&["plugin", "marketplace", "add", market, "--json"])["marketplace"],
        "examples"
    );
    assert_eq!(
        action(&["plugin", "marketplace", "list", "--json"])[0]["source"],
        "directory"
    );
    for _ in 0..2 {
        let install = action(&[
            "plugin",
            "install",
            "entry@examples",
            "--scope",
            "project",
            "--json",
        ]);
        assert_eq!(install["outcome"], "ok");
        assert_eq!(install["pluginId"], "entry@examples");
        assert_eq!(install["scope"], "project");
    }
    let listing = || action(&["plugin", "list", "--json"]);
    assert_eq!(listing().as_array().unwrap().len(), 1);
    assert_eq!(listing()[0]["enabled"], true);
    assert_eq!(listing()[0]["readFromFolder"], json!(plugin));
    run(&["-p", "--no-session-persistence", "/examples:check"]);
    assert_eq!(
        std::fs::read_to_string(work.join("used-plugin")).unwrap(),
        "active"
    );

    let disable = action(&["plugin", "disable", "entry", "--json"]);
    assert_eq!(disable["scope"], "project");
    assert_eq!(listing()[0]["enabled"], false);
    let enable = action(&["plugin", "enable", "entry", "--scope", "local", "--json"]);
    assert_eq!(enable["scope"], "local");
    assert_eq!(listing()[0]["enabled"], true);
    assert_eq!(
        action(&["plugin", "disable", "entry", "--json"])["scope"],
        "local"
    );
    assert_eq!(listing()[0]["enabled"], false);
    let user: Value =
        serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert_eq!(user["model"], "sonnet");
    assert_eq!(
        user["extraKnownMarketplaces"]["examples"]["source"]["path"],
        json!(marketplace)
    );
}

#[test]
fn plugin_uninstall_and_marketplace_remove_respect_scope_and_preserve_shared_data() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let project = workspace.path("project");
    let catalog = workspace.path("catalog");
    let source = catalog.join("demo/.claude-plugin");
    for dir in [&config, &project, &source, &catalog.join(".claude-plugin")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(
        source.join("plugin.json"),
        r#"{"name":"demo","version":"1.0.0"}"#,
    )
    .unwrap();
    std::fs::write(
        catalog.join(".claude-plugin/marketplace.json"),
        r#"{"name":"removal","owner":{"name":"Fixture"},"plugins":[{"name":"demo","source":"./demo"}]}"#,
    )
    .unwrap();
    let invoke = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .args(args)
            .arg("--json")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let run = |args: &[&str]| {
        let output = invoke(args);
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let catalog_path = catalog.to_str().unwrap();
    for scope in ["user", "project"] {
        run(&[
            "plugin",
            "marketplace",
            "add",
            catalog_path,
            "--scope",
            scope,
        ]);
        run(&["plugin", "install", "demo@removal", "--scope", scope]);
    }
    let data = registry.join("data/demo-removal");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("note.txt"), "shared").unwrap();
    let user_settings = config.join("settings.json");
    let project_settings = project.join(".claude/settings.json");
    let read =
        |file: &Path| serde_json::from_slice::<Value>(&std::fs::read(file).unwrap()).unwrap();
    let mut user = read(&user_settings);
    user["pluginConfigs"] =
        json!({"demo@removal":{"mode":"fixture"},"other@another":{"mode":"stay"}});
    std::fs::write(&user_settings, user.to_string()).unwrap();

    let wrong_scope = invoke(&["plugin", "rm", "demo", "--scope", "local"]);
    assert!(!wrong_scope.status.success(), "{:?}", text(&wrong_scope));
    let failure: Value = serde_json::from_slice(&wrong_scope.stdout).unwrap();
    assert_eq!(failure["failureCode"], "not_installed_at_scope");
    let lock = std::fs::File::open(registry.join(".noa-code-plugin-mutations.lock")).unwrap();
    let lock = FileLock::try_exclusive(lock).unwrap();
    let busy = invoke(&["plugin", "uninstall", "demo"]);
    assert!(!busy.status.success());
    assert!(String::from_utf8_lossy(&busy.stderr).contains("Cannot lock plugin changes"));
    assert_eq!(read(&user_settings)["enabledPlugins"]["demo@removal"], true);
    drop(lock);
    let removed = run(&["plugin", "uninstall", "demo"]);
    assert_eq!(removed["scope"], "user");
    assert_eq!(removed["pluginId"], "demo@removal");
    assert_eq!(
        read(&user_settings)["enabledPlugins"]["demo@removal"],
        Value::Null
    );
    assert_eq!(
        read(&project_settings)["enabledPlugins"]["demo@removal"],
        true
    );
    assert_eq!(
        read(&user_settings)["pluginConfigs"]["demo@removal"]["mode"],
        "fixture"
    );
    assert!(data.is_dir());

    let removed = run(&[
        "plugin",
        "remove",
        "demo",
        "--scope",
        "project",
        "--keep-data",
    ]);
    assert_eq!(removed["keptData"], true);
    assert_eq!(run(&["plugin", "list"]), json!([]));
    assert!(data.is_dir());
    assert_eq!(
        read(&user_settings)["pluginConfigs"]["demo@removal"],
        Value::Null
    );
    assert_eq!(
        read(&user_settings)["pluginConfigs"]["other@another"]["mode"],
        "stay"
    );
    run(&["plugin", "install", "demo", "--scope", "project"]);
    run(&["plugin", "marketplace", "rm", "removal", "--scope", "user"]);
    assert_eq!(
        run(&["plugin", "marketplace", "list"])
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(run(&["plugin", "list"])[0]["scope"], "project");
    assert!(data.is_dir());
    let removed = run(&["plugin", "marketplace", "remove", "removal"]);
    assert_eq!(removed["marketplace"], "removal");
    assert_eq!(run(&["plugin", "marketplace", "list"]), json!([]));
    assert_eq!(run(&["plugin", "list"]), json!([]));
    assert!(!data.exists());
    assert!(source.join("plugin.json").is_file());
    assert_eq!(
        read(&project_settings)["extraKnownMarketplaces"]["removal"],
        Value::Null
    );
    assert_eq!(
        read(&project_settings)["enabledPlugins"]["demo@removal"],
        Value::Null
    );

    run(&["plugin", "marketplace", "add", catalog_path]);
    run(&["plugin", "install", "demo"]);
    let outside = workspace.path("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("note.txt"), "outside").unwrap();
    std::os::unix::fs::symlink(&outside, &data).unwrap();
    let removed = run(&["plugin", "uninstall", "demo"]);
    assert_eq!(removed["keptData"], true);
    assert_eq!(run(&["plugin", "list"]), json!([]));
    assert_eq!(
        std::fs::read_to_string(outside.join("note.txt")).unwrap(),
        "outside"
    );
}

#[test]
fn installed_plugins_list_scopes_and_load_the_applicable_cached_copy() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let other = workspace.path("other");
    let config = workspace.path("claude-home");
    let registry = workspace.path("plugin-registry");
    let marketplace = registry.join("marketplaces/catalog");
    let local_market = workspace.path("local-market");
    for directory in [&project, &other, &config, &marketplace] {
        std::fs::create_dir_all(directory).unwrap();
    }
    std::fs::create_dir(project.join(".git")).unwrap();
    std::fs::write(
        config.join("settings.json"),
        r#"{"enabledPlugins":{"entry@catalog":true,"unsafe@catalog":true,"entry@local-market":true,"loose@local-market":true}}"#,
    )
    .unwrap();
    std::fs::write(
        registry.join("known_marketplaces.json"),
        json!({"catalog":{"source":{"source":"github","repo":"fixture/catalog"},
                         "installLocation":marketplace},
               "local-market":{"source":{"source":"directory","path":local_market},
                               "installLocation":local_market}})
        .to_string(),
    )
    .unwrap();
    let make_plugin = |root: &Path, name, marker| {
        std::fs::create_dir_all(root.join(".claude-plugin")).unwrap();
        std::fs::write(
            root.join(".claude-plugin/plugin.json"),
            json!({"name":name,"version":"1.0.0","commands":{"check":{"content":"Read examples."}},
            "hooks":{"UserPromptExpansion":[{"matcher":format!("^{name}:check$"),"hooks":[
                {"type":"command","command":format!("printf '%s' {marker} > used-plugin; exit 2")}
            ]}]}})
            .to_string(),
        )
        .unwrap();
    };
    let user = registry.join("cache/catalog/entry/1.0.0");
    let scoped = registry.join("cache/catalog/entry/2.0.0");
    let unconfigured = registry.join("cache/catalog/unconfigured/1.0.0");
    let unchecked = workspace.path("unregistered-path");
    let inline = workspace.path("inline");
    for (root, marker) in [
        (&user, "user"),
        (&scoped, "project"),
        (&unchecked, "outside"),
        (&inline, "inline"),
    ] {
        make_plugin(root, "actual", marker);
    }
    make_plugin(&unconfigured, "secondary", "trusted");
    std::fs::create_dir_all(project.join(".claude")).unwrap();
    std::fs::write(
        project.join(".claude/settings.json"),
        r#"{"enabledPlugins":{"unconfigured@catalog":true}}"#,
    )
    .unwrap();
    let folder_plugin = local_market.join("source/one");
    make_plugin(&folder_plugin, "in-place", "folder");
    make_plugin(
        &local_market.join("source/loose"),
        "loose-plugin",
        "uninstalled",
    );
    std::fs::create_dir_all(local_market.join(".claude-plugin")).unwrap();
    std::fs::write(
        local_market.join(".claude-plugin/marketplace.json"),
        r#"{"name":"local-market","plugins":[{"name":"entry","source":"./source/one"},{"name":"loose","source":"./source/loose"}]}"#,
    )
    .unwrap();
    std::fs::write(
        registry.join("installed_plugins.json"),
        json!({"version":2,"plugins":{
            "entry@catalog":[
                {"scope":"user","installPath":user,"version":"1.0.0"},
                {"scope":"project","installPath":scoped,"version":"2.0.0","projectPath":project}
            ],
            "unconfigured@catalog":[{"scope":"user","installPath":unconfigured,"version":"1.0.0"}],
            "unsafe@catalog":[{"scope":"user","installPath":unchecked,"version":"1.0.0"}],
            "entry@local-market":[{"scope":"user","installPath":registry.join("cache/local-market/entry/0.5.0"),
                                   "version":"0.5.0"}]
        }})
        .to_string(),
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .stdin(Stdio::null());
        command
    };
    let output = command()
        .current_dir(&project)
        .arg("--plugin-dir")
        .arg(&inline)
        .args(["plugin", "list", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        rows.iter()
            .any(|row| row["id"] == "actual@inline" && row["scope"] == "session")
    );
    assert!(rows.iter().any(|row| row["id"] == "entry@catalog"
        && row["scope"] == "project"
        && row["projectPath"] == json!(project)
        && row["version"] == "2.0.0"
        && row["enabled"] == true));
    assert!(
        rows.iter()
            .any(|row| row["id"] == "unconfigured@catalog" && row["enabled"] == false)
    );
    let unsafe_row = rows
        .iter()
        .find(|row| row["id"] == "unsafe@catalog")
        .unwrap();
    assert!(unsafe_row["errors"].is_array(), "{unsafe_row}");
    let in_place = rows
        .iter()
        .find(|row| row["id"] == "entry@local-market")
        .unwrap();
    assert_eq!(in_place["readFromFolder"], json!(folder_plugin));
    assert_eq!(in_place["folderVersion"], "1.0.0");
    assert!(!rows.iter().any(|row| row["id"] == "loose@local-market"));
    let trusted = command()
        .current_dir(&project)
        .args(["--trust-project-instructions", "plugin", "list", "--json"])
        .output()
        .unwrap();
    assert!(trusted.status.success(), "{:?}", text(&trusted));
    let trusted: Vec<Value> = serde_json::from_slice(&trusted.stdout).unwrap();
    assert!(
        trusted
            .iter()
            .any(|row| row["id"] == "unconfigured@catalog" && row["enabled"] == true)
    );

    for (directory, prompt, expected, extra) in [
        (&project, "/actual:check", "project", None),
        (&other, "/actual:check", "user", None),
        (&project, "/actual:check", "inline", Some(inline.as_path())),
        (&project, "/in-place:check", "folder", None),
        (&project, "/loose-plugin:check", "uninstalled", None),
    ] {
        let mut run = command();
        run.current_dir(directory)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .args(["-p", "--no-session-persistence"]);
        if let Some(extra) = extra {
            run.arg("--plugin-dir").arg(extra);
        }
        let output = run.arg(prompt).output().unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        assert_eq!(
            std::fs::read_to_string(directory.join("used-plugin")).unwrap(),
            expected
        );
    }
}
