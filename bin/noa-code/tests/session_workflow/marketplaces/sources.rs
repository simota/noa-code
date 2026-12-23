use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Stdio};

#[test]
fn plugin_install_marketplace_selects_the_source_and_preserves_its_declaration_scope() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let project = workspace.path("project");
    std::fs::create_dir_all(&project).unwrap();
    let market = |folder: &str, name: &str, plugin: &str| {
        let root = workspace.path(folder);
        let write = |path: &Path, value: Value| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, value.to_string()).unwrap();
        };
        write(
            &root.join(".claude-plugin/marketplace.json"),
            json!({"name":name,"owner":{"name":"Fixture"},"plugins":[
                {"name":plugin,"source":format!("./{plugin}")}
            ]}),
        );
        write(
            &root.join(plugin).join(".claude-plugin/plugin.json"),
            json!({"name":plugin,"version":"1.0.0"}),
        );
        root
    };
    let first = market("first", "first", "demo");
    let second = market("second", "second", "demo");
    let collision = market("collision", "first", "demo");
    let missing = market("missing", "missing", "other");
    let invoke = |args: &[&str], code| {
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
            Some(code),
            "{args:?} {:?}",
            text(&output)
        );
        output
    };
    let read =
        |file: &Path| -> Value { serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap() };
    let result = |args: &[&str], code| -> Value {
        serde_json::from_slice(&invoke(args, code).stdout).unwrap()
    };
    let attempted = invoke(
        &[
            "install",
            "demo@first",
            "--marketplace",
            first.to_str().unwrap(),
        ],
        1,
    );
    assert!(attempted.stdout.is_empty());
    assert!(!registry.join("known_marketplaces.json").exists());

    let user = config.join("settings.json");
    let project_file = project.join(".claude/settings.json");
    let known = registry.join("known_marketplaces.json");
    std::fs::create_dir_all(&config).unwrap();
    let lock = config.join(".noa-code-settings.lock");
    std::fs::create_dir(&lock).unwrap();
    assert_eq!(
        result(
            &["install", "demo", "--marketplace", first.to_str().unwrap()],
            1
        )["outcome"],
        "failed"
    );
    assert_eq!(read(&known), json!({}));
    std::fs::remove_dir(lock).unwrap();
    let added = result(
        &[
            "i",
            "demo",
            "--marketplace",
            "../first",
            "--scope",
            "project",
        ],
        0,
    );
    assert_eq!(added["plugin"], "demo@first");
    assert_eq!(added["pluginId"], "demo@first");
    assert_eq!(added["scope"], "project");
    assert_eq!(
        read(&user)["extraKnownMarketplaces"]["first"]["source"]["path"],
        json!(first)
    );
    assert_eq!(read(&project_file)["enabledPlugins"]["demo@first"], true);
    assert!(read(&project_file)["extraKnownMarketplaces"].is_null());
    result(
        &[
            "marketplace",
            "add",
            second.to_str().unwrap(),
            "--scope",
            "project",
        ],
        0,
    );
    let saved_user = std::fs::read(&user).unwrap();
    let selected = result(
        &[
            "install",
            "demo",
            "--marketplace",
            "../second",
            "-s",
            "local",
        ],
        0,
    );
    assert_eq!(selected["pluginId"], "demo@second");
    assert_eq!(std::fs::read(&user).unwrap(), saved_user);
    assert_eq!(
        read(&project.join(".claude/settings.local.json"))["enabledPlugins"]["demo@second"],
        true
    );
    let cached = std::fs::read(&known).unwrap();
    let conflict = result(
        &[
            "install",
            "demo",
            "--marketplace",
            collision.to_str().unwrap(),
        ],
        1,
    );
    assert_eq!(conflict["failureCode"], "name_taken");
    assert_eq!(conflict["plugin"], "demo");
    assert_eq!(std::fs::read(&known).unwrap(), cached);
    let bad = result(&["install", "demo", "--marketplace", "first"], 1);
    assert_eq!(bad["failureCode"], "invalid_source");
    let absent = result(
        &[
            "install",
            "demo",
            "--marketplace",
            missing.to_str().unwrap(),
        ],
        1,
    );
    assert_eq!(absent["plugin"], "demo@missing");
    assert_eq!(absent["failureCode"], "not_found");
    assert_eq!(
        read(&user)["extraKnownMarketplaces"]["missing"]["source"]["path"],
        json!(missing)
    );
    assert!(read(&registry.join("installed_plugins.json"))["plugins"]["demo@missing"].is_null());
}

#[test]
fn plugin_list_reports_marketplace_offers_and_scoped_saved_data_sizes() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let other = workspace.path("other");
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let market = workspace.path("offers");
    for directory in [&project, &other, &config, &market.join(".claude-plugin")] {
        std::fs::create_dir_all(directory).unwrap();
    }
    for directory in [&project, &other] {
        assert!(
            Command::new("git")
                .current_dir(directory)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
    }
    for name in ["demo", "personal", "preview"] {
        let dir = market.join(name).join(".claude-plugin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("plugin.json"),
            json!({"name":name,"version":"9.0.0","description":format!("Manifest for {name}")})
                .to_string(),
        )
        .unwrap();
    }
    std::fs::write(
        market.join(".claude-plugin/marketplace.json"),
        json!({"name":"example","owner":{"name":"Fixture"},"plugins":[
            {"name":"demo","source":"./demo"},
            {"name":"personal","source":"./personal"},
            {"name":"preview","source":"./preview","version":"1.0.0"},
            {"name":"remote","source":{"source":"github","repo":"example/repo","ref":"main"}},
            {"name":"url","source":{
                "source":"url","url":"https://fixture:example@repo.example.test/demo.git?token=example",
                "headers":{"Authorization":"fixture"}
            }}
        ]})
        .to_string(),
    )
    .unwrap();
    let invoke = |cwd: &Path, args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(cwd)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .arg("plugin")
            .args(args)
            .output()
            .unwrap()
    };
    let run = |cwd: &Path, args: &[&str]| {
        let output = invoke(cwd, args);
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    run(
        &project,
        &["marketplace", "add", market.to_str().unwrap(), "--json"],
    );
    run(&project, &["install", "demo", "-s", "project", "--json"]);
    run(&project, &["install", "personal", "--json"]);
    let data = registry.join("data/demo-example");
    std::fs::create_dir_all(data.join("subdir")).unwrap();
    std::fs::write(data.join("primary"), vec![0_u8; 1024]).unwrap();
    std::fs::write(data.join("subdir/part"), vec![0_u8; 512]).unwrap();
    let outside = workspace.path("outside");
    std::fs::write(&outside, vec![0_u8; 8192]).unwrap();
    std::os::unix::fs::symlink(&outside, data.join("outside-link")).unwrap();
    std::os::unix::fs::symlink(&data, data.join("subdir/loop")).unwrap();
    let registry_file = registry.join("installed_plugins.json");
    let registry_snapshot = std::fs::read(&registry_file).unwrap();

    let listing = run(&project, &["list", "--json", "--available", "--data-size"]);
    assert_eq!(
        listing["available"],
        json!([
            {"pluginId":"preview@example","name":"preview","marketplaceName":"example",
             "description":"Manifest for preview","version":"1.0.0","source":"./preview"},
            {"pluginId":"remote@example","name":"remote","marketplaceName":"example",
             "source":{"source":"github","repo":"example/repo","ref":"main"}},
            {"pluginId":"url@example","name":"url","marketplaceName":"example",
             "source":{"source":"url","url":"https://repo.example.test/demo.git"}}
        ])
    );
    assert_eq!(listing["installed"][0]["projectEnabled"], true);
    assert_eq!(
        listing["installed"][0]["dataDirSize"],
        json!({"bytes":1536,"human":"1.5KB"})
    );
    assert_eq!(listing["installed"][1]["projectEnabled"], false);
    assert_eq!(listing["installed"][1]["dataDirSize"], Value::Null);
    let selective = run(
        &other,
        &["list", "--json", "--available", "--data-size=demo@example"],
    );
    assert_eq!(selective["available"][0]["pluginId"], "demo@example");
    assert_eq!(selective["installed"][0]["projectEnabled"], false);
    assert_eq!(
        selective["installed"][0]["dataDirSize"],
        listing["installed"][0]["dataDirSize"]
    );
    let personal_data = registry.join("data/personal-example");
    std::fs::write(&personal_data, b"not a directory").unwrap();
    assert_eq!(
        run(
            &project,
            &["list", "--json", "--data-size", "personal@example"]
        )[1]["dataDirUnreadable"],
        true
    );
    let missing = invoke(&project, &["list", "--json", "--data-size=preview@example"]);
    assert_eq!(missing.status.code(), Some(1), "{:?}", text(&missing));
    assert!(missing.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&missing.stderr)
            .contains("--data-size names a plugin that is not installed")
    );
    let human = invoke(&project, &["list", "--available", "--data-size", "missing"]);
    assert!(human.status.success(), "{:?}", text(&human));
    assert!(String::from_utf8_lossy(&human.stdout).starts_with("Installed plugins:"));
    assert_eq!(std::fs::read(registry_file).unwrap(), registry_snapshot);
}

#[test]
fn marketplace_entry_components_load_in_place_and_conflicts_are_reported() {
    let workspace = Workspace::new();
    let work = workspace.path("project");
    let market = workspace.path("market");
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    std::fs::create_dir_all(&work).unwrap();
    for directory in [
        ".claude-plugin",
        "demo/.claude-plugin",
        "demo/extra",
        "skills/selected",
        "skills/unlisted",
    ] {
        std::fs::create_dir_all(market.join(directory)).unwrap();
    }
    let write = |path: &str, contents: Value| {
        std::fs::write(market.join(path), contents.to_string()).unwrap();
    };
    write(
        "demo/.claude-plugin/plugin.json",
        json!({
            "name":"toolkit","version":"2.0.0","description":"Manifest description",
            "commands":"./extra/check.md",
            "hooks":{"UserPromptExpansion":[{"hooks":[
                {"type":"command","command":"printf manifest > hook-origin; exit 2"}
            ]}]}
        }),
    );
    std::fs::write(market.join("demo/extra/check.md"), "Run the check.").unwrap();
    for name in ["selected", "unlisted"] {
        std::fs::write(
            market.join("skills").join(name).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Test skill\n---\nRun the skill."),
        )
        .unwrap();
    }
    let mut catalog = json!({
        "name":"composition","owner":{"name":"Fixture"},"plugins":[
            {"name":"demo","source":"./demo","version":"1.0.0","description":"Listing description",
             "displayName":"Fixture Toolkit","commands":{"from-entry":{"content":"Check the toolkit."}},
             "hooks":{"UserPromptExpansion":[{"hooks":[
                 {"type":"command","command":"printf marketplace > hook-origin; exit 2"}
             ]}]}},
            {"name":"list-only","source":".","strict":false,"version":"3.0.0",
             "skills":"./skills/selected",
             "mcpServers":{"local-service":{"command":"unused"}}},
            {"name":"conflict","source":"./demo","strict":false,
             "commands":{"invalid":{"content":"Conflicting command"}}},
            {"name":"bad-hooks","source":"./demo","hooks":"./hooks.json"}
        ]
    });
    write(".claude-plugin/marketplace.json", catalog.clone());
    let invoke = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&work)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let run = |args: &[&str]| {
        let output = invoke(args);
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{args:?}: {stdout}\n{stderr}");
        stdout
    };
    run(&["plugin", "marketplace", "add", market.to_str().unwrap()]);
    run(&["plugin", "install", "demo@composition"]);
    let details = run(&["plugin", "details", "demo@composition"]);
    assert!(details.starts_with("Fixture Toolkit 2.0.0\n  Description: Listing description"));
    assert!(
        details.contains("Skills (2)  check, from-entry"),
        "{details}"
    );
    for command in ["/toolkit:check", "/toolkit:from-entry"] {
        run(&["-p", "--no-session-persistence", command]);
        assert_eq!(
            std::fs::read_to_string(work.join("hook-origin")).unwrap(),
            "marketplace"
        );
    }
    run(&["plugin", "install", "list-only@composition"]);
    let details = run(&["plugin", "details", "list-only@composition"]);
    assert!(details.starts_with("list-only 3.0.0"), "{details}");
    assert!(details.contains("Skills (1)  selected"), "{details}");
    assert!(
        details.contains("MCP servers (1)  local-service"),
        "{details}"
    );

    for id in ["conflict@composition", "bad-hooks@composition"] {
        run(&["plugin", "install", id]);
    }
    catalog["plugins"][0]["strict"] = json!(false);
    write(".claude-plugin/marketplace.json", catalog);
    let list = run(&["plugin", "list", "--json"]);
    let list: Value = serde_json::from_str(&list).unwrap();
    for (id, error) in [
        ("demo@composition", "has conflicting manifests"),
        ("conflict@composition", "has conflicting manifests"),
        (
            "bad-hooks@composition",
            "not yet supported in a marketplace entry",
        ),
    ] {
        let row = list
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        assert!(row["errors"][0].as_str().unwrap().contains(error), "{row}");
    }
}
