use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::run_on_terminal;
use crate::support::workspace::Workspace;
use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

#[test]
fn plugin_prune_removes_only_unreachable_auto_installs_at_the_selected_scope() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let market = workspace.path("market");
    for dir in [&project, &config, &market.join(".claude-plugin")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let tree = [
        ("root", &["middle"][..]),
        ("middle", &["leaf"][..]),
        ("leaf", &[][..]),
    ];
    let entries: Vec<_> = tree
        .into_iter()
        .map(|(name, dependencies)| {
            let dir = market.join(name).join(".claude-plugin");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("plugin.json"),
                json!({"name":name,"version":"1.0.0"}).to_string(),
            )
            .unwrap();
            json!({"name":name,"source":format!("./{name}"),"dependencies":dependencies})
        })
        .collect();
    std::fs::write(
        market.join(".claude-plugin/marketplace.json"),
        json!({
            "name":"prune-example","owner":{"name":"Fixture"},"plugins":entries
        })
        .to_string(),
    )
    .unwrap();
    let invoke = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .arg("plugin")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let run = |args: &[&str]| {
        let output = invoke(args);
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
        text(&output).0
    };
    let read =
        |file: &Path| serde_json::from_slice::<Value>(&std::fs::read(file).unwrap()).unwrap();
    let installs = registry.join("installed_plugins.json");
    let records = || read(&installs)["plugins"].clone();
    run(&["marketplace", "add", market.to_str().unwrap()]);
    run(&["install", "root", "--scope", "project"]);
    let not_installed = invoke(&["disable", "root", "--scope", "user", "--json"]);
    assert!(!not_installed.status.success());
    let failure: Value = serde_json::from_slice(&not_installed.stdout).unwrap();
    assert_eq!(failure["failureCode"], "not_installed_at_scope");
    run(&["install", "root", "--scope", "user"]);
    run(&["disable", "leaf", "--scope", "user"]);
    let blocked = invoke(&["disable", "leaf", "--scope", "project", "--json"]);
    assert!(!blocked.status.success());
    let failure: Value = serde_json::from_slice(&blocked.stdout).unwrap();
    assert_eq!(failure["reverseDependents"], json!(["middle"]));
    assert_eq!(
        failure["disableFirst"],
        json!(["root@prune-example", "middle@prune-example"])
    );
    run(&["disable", "root", "--scope", "project"]);
    assert!(run(&["prune", "--scope", "project", "--dry-run"]).contains("Nothing to prune"));
    run(&["install", "leaf", "--scope", "project"]);
    let uninstalled = run(&["uninstall", "root", "--scope", "project"]);
    assert!(uninstalled.contains("Run `noa-code plugin prune --scope project` to remove."));
    let data_middle = registry.join("data/middle-prune-example");
    let data_leaf = registry.join("data/leaf-prune-example");
    for dir in [&data_middle, &data_leaf] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("fixture.txt"), "shared").unwrap();
    }
    let before = records();
    let dry = run(&["autoremove", "--scope", "project", "--dry-run", "--yes"]);
    assert!(
        dry.contains("middle@prune-example") && dry.contains("dry run"),
        "{dry}"
    );
    assert!(!dry.contains("leaf@prune-example"));
    assert!(run(&["prune", "--scope", "project"]).contains("Not a TTY"));
    assert_eq!(records(), before);

    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(project.join(".claude/.noa-code-settings.lock"))
        .unwrap();
    let lock = FileLock::try_exclusive(lock).unwrap();
    let busy = invoke(&["prune", "--scope", "project", "-y"]);
    assert!(!busy.status.success(), "{:?}", text(&busy));
    assert_eq!(records(), before);
    assert!(data_middle.exists());
    drop(lock);
    let pruned = run(&["prune", "--scope", "project", "-y"]);
    assert_eq!(pruned.trim(), "Removed 1 auto-installed plugin: middle");
    assert_eq!(records()["middle@prune-example"][0]["scope"], "user");
    assert_eq!(
        records()["middle@prune-example"].as_array().unwrap().len(),
        1
    );
    assert!(data_middle.exists());

    run(&["uninstall", "root", "--scope", "user"]);
    let pruned = run(&["prune", "--yes"]);
    assert!(
        pruned.contains("Removed 2 auto-installed plugins")
            && pruned.contains("middle")
            && pruned.contains("leaf")
    );
    assert_eq!(records()["middle@prune-example"], Value::Null);
    assert!(!data_middle.exists());
    assert!(data_leaf.exists());
    assert_eq!(records()["leaf@prune-example"][0]["scope"], "project");
    assert_eq!(records()["leaf@prune-example"][0]["auto"], Value::Null);
    assert!(run(&["prune", "--dry-run"]).contains("Nothing to prune"));
}

#[test]
fn plugin_update_and_sdk_reload_reconcile_dependencies_without_reenabling_disabled_plugins() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    let project = workspace.path("project");
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let market = workspace.path("market");
    for directory in [&project, &config, &market.join(".claude-plugin")] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let manifest = |name: &str, value: Value| {
        let directory = market.join(name).join(".claude-plugin");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("plugin.json"), value.to_string()).unwrap();
    };
    let names = ["app", "first", "held", "late", "second"];
    let entries: Vec<_> = names
        .iter()
        .map(|name| json!({"name":name,"source":format!("./{name}")}))
        .collect();
    std::fs::write(
        market.join(".claude-plugin/marketplace.json"),
        json!({
            "name":"repair","owner":{"name":"Fixture"},"plugins":entries,
        })
        .to_string(),
    )
    .unwrap();
    let app = |version: &str, deps: &[&str]| {
        manifest(
            "app",
            json!({"name":"app","version":version,"dependencies":deps}),
        );
    };
    app("1.0.0", &[]);
    for name in ["first", "held"] {
        manifest(name, json!({"name":name,"version":"1.0.0"}));
    }
    manifest(
        "second",
        json!({
            "name":"second","version":"1.0.0",
            "commands":{"check":{"content":"Check that the dependency is active."}},
            "hooks":{"UserPromptExpansion":[{"matcher":"^second:check$","hooks":[
                {"type":"command","command":"printf 'active' > panel-dependency; exit 2"}
            ]}]}
        }),
    );
    manifest(
        "late",
        json!({
            "name":"late","version":"1.0.0",
            "commands":{"check":{"content":"Check that the dependency is active."}},
            "hooks":{"UserPromptExpansion":[{"matcher":"^late:check$","hooks":[
                {"type":"command","command":"printf 'active' > reload-dependency; exit 2"}
            ]}]}
        }),
    );
    std::fs::write(
        market.join("late/.lsp.json"),
        json!({
            "server":{"command":"false","extensionToLanguage":{".fixture":"fixture"}}
        })
        .to_string(),
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env_remove("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC");
        command
    };
    let plugin = |args: &[&str], offline: bool| {
        let mut command = command();
        if offline {
            command.env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
        }
        let output = command
            .arg("plugin")
            .args(args)
            .arg("--json")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let read =
        |file: &Path| serde_json::from_slice::<Value>(&std::fs::read(file).unwrap()).unwrap();
    let rows = || read(&registry.join("installed_plugins.json"))["plugins"].clone();
    let enabled = || read(&project.join(".claude/settings.json"))["enabledPlugins"].clone();

    plugin(&["marketplace", "add", market.to_str().unwrap()], false);
    for scope in ["user", "project"] {
        plugin(&["install", "app@repair", "--scope", scope], false);
    }
    app("2.0.0", &["first"]);
    let deferred = plugin(&["update", "app@repair"], true);
    assert_eq!(deferred["scope"], "project");
    assert_eq!(deferred["oldVersion"], "1.0.0");
    assert_eq!(deferred["newVersion"], "2.0.0");
    assert_eq!(deferred["updateOutcome"], "updated");
    assert!(
        deferred["message"]
            .as_str()
            .unwrap()
            .contains("first@repair")
    );
    assert_eq!(rows()["first@repair"], Value::Null);
    let retried = plugin(&["update", "app@repair"], false);
    assert_eq!(retried["updateOutcome"], "up_to_date");
    assert!(
        retried["message"]
            .as_str()
            .unwrap()
            .contains("(+ 1 dependency: first)")
    );
    assert_eq!(rows()["app@repair"][0]["version"], "1.0.0");
    assert_eq!(rows()["app@repair"][1]["version"], "2.0.0");
    assert_eq!(rows()["first@repair"][0]["scope"], "project");
    assert_eq!(rows()["first@repair"][0]["auto"], true);
    assert_eq!(enabled()["first@repair"], true);

    app("2.0.0", &["first", "second"]);
    let mut repl = command();
    repl.args(["--plain"]);
    let updated = run_on_terminal(repl, &[], "/plugin manage\n1\n3\n\n/second:check\n/exit\n");
    let (stdout, stderr) = text(&updated);
    assert!(updated.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("app@repair is already at the latest version (2.0.0)"),
        "{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("(+ 1 dependency: second)"),
        "{stdout}\n{stderr}"
    );
    assert!(stdout.contains("Reloaded:"), "{stdout}\n{stderr}");
    assert_eq!(
        std::fs::read_to_string(project.join("panel-dependency")).unwrap(),
        "active"
    );

    plugin(&["disable", "app@repair", "--scope", "project"], false);
    app("3.0.0", &["first", "late"]);
    let disabled = plugin(&["update", "app@repair"], false);
    assert_eq!(disabled["newVersion"], "3.0.0");
    assert_eq!(rows()["late@repair"], Value::Null);
    assert_eq!(enabled()["app@repair"], false);
    plugin(&["install", "late@repair", "--scope", "project"], false);
    plugin(&["enable", "app@repair", "--scope", "project"], false);
    plugin(&["uninstall", "late@repair", "--scope", "project"], false);
    plugin(&["install", "held@repair", "--scope", "project"], false);
    plugin(&["disable", "held@repair", "--scope", "project"], false);
    app("4.0.0", &["first", "held", "late"]);
    let session = workspace.path("existing.jsonl");
    drop(
        Session::save(
            &session,
            SessionConfig {
                cwd: project.clone(),
                provider: "anthropic".into(),
                model: "claude-haiku-5-5".into(),
                effort: "medium".into(),
                permissions: "workspace-write".into(),
                compaction: false,
                system: "Fixture".into(),
                agent: None,
            },
            &[
                Message {
                    role: Role::User,
                    blocks: vec![Block::Text("Original request".into())],
                },
                Message {
                    role: Role::Assistant,
                    blocks: vec![Block::Text("Original answer".into())],
                },
            ],
            Some(&StopReason::EndTurn),
        )
        .unwrap(),
    );
    let original = std::fs::read(&session).unwrap();
    let mut child = command()
        .args(["-p", "--resume"])
        .arg(&session)
        .args([
            "--no-session-persistence",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ])
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for prompt in ["/reload-plugins", "/reload-plugins --force", "/late:check"] {
        writeln!(
            input,
            "{}",
            json!({"type":"user","message":{"role":"user","content":prompt}})
        )
        .unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let results: Vec<_> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["type"] == "result")
        .collect();
    assert_eq!(results.len(), 3, "{results:?}");
    let deferred = results[0]["result"].as_str().unwrap();
    assert!(deferred.contains("changes the LSP tool"), "{deferred}");
    assert!(
        deferred.contains("(+ 1 dependency: late) installed but not applied"),
        "{deferred}"
    );
    let reloaded = results[1]["result"].as_str().unwrap();
    assert!(
        reloaded.contains("Reloaded")
            && reloaded.contains("held@repair")
            && reloaded.contains("is disabled"),
        "{reloaded}"
    );
    assert_eq!(
        std::fs::read_to_string(project.join("reload-dependency")).unwrap(),
        "active"
    );
    assert_eq!(rows()["late@repair"][0]["scope"], "project");
    assert_eq!(rows()["late@repair"][0]["auto"], true);
    assert_eq!(rows()["app@repair"][1]["version"], "3.0.0");
    assert_eq!(enabled()["held@repair"], false);
    assert_eq!(std::fs::read(&session).unwrap(), original);
}

#[test]
fn plugin_dependency_failures_apply_the_root_allowlist_and_keep_registry_consistent() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let settings_dir = project.join(".claude");
    for dir in [&settings_dir, &config] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(settings_dir.join("settings.json"), r#"{"model":"sonnet"}"#).unwrap();
    let catalog = |market: &str, allowed: &[&str], rows: &[(&str, Value, Value)]| {
        let root = workspace.path(market);
        for (name, _, manifest) in rows {
            let dir = root.join(name).join(".claude-plugin");
            std::fs::create_dir_all(&dir).unwrap();
            let mut manifest = manifest.clone();
            manifest["name"] = json!(name);
            std::fs::write(dir.join("plugin.json"), manifest.to_string()).unwrap();
        }
        let mut entries = Vec::new();
        for (name, entry, _) in rows {
            let mut entry = entry.clone();
            entry["name"] = json!(name);
            entry["source"] = json!(format!("./{name}"));
            entries.push(entry);
        }
        let directory = root.join(".claude-plugin");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("marketplace.json"),
            json!({
                "name":market,"owner":{"name":"Fixture"},
                "allowCrossMarketplaceDependenciesOn":allowed,"plugins":entries
            })
            .to_string(),
        )
        .unwrap();
        root
    };
    let app = ("app", json!({"dependencies":["support@second"]}), json!({}));
    let entries = [
        app,
        ("broken", json!({"dependencies":["missing"]}), json!({})),
        ("a", json!({"dependencies":["b"]}), json!({})),
        ("b", json!({"dependencies":["a"]}), json!({})),
        ("soft", json!({}), json!({"dependencies":["missing"]})),
    ];
    let root = catalog("first", &["second"], &entries);
    let second = catalog(
        "second",
        &["third"],
        &[(
            "support",
            json!({"dependencies":["shared@third"]}),
            json!({}),
        )],
    );
    let third = catalog("third", &[], &[("shared", json!({}), json!({}))]);
    let command = |args: &[&str]| {
        let out = noa_code_command(None, None)
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .args(args)
            .arg("--json")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let reply: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|error| panic!("{args:?}: {error} {:?}", text(&out)));
        (out.status.success(), reply)
    };
    for path in [&root, &second, &third] {
        assert!(command(&["plugin", "marketplace", "add", path.to_str().unwrap()]).0);
    }
    for (name, message) in [
        ("app", "allowCrossMarketplaceDependenciesOn"),
        ("a", "Dependency cycle"),
        ("broken", "missing@first"),
    ] {
        let (success, result) = command(&["plugin", "install", name, "--scope", "project"]);
        assert!(!success, "{result}");
        assert_eq!(result["failureCode"], "dependency_resolution_failed");
        assert!(
            result["message"].as_str().unwrap().contains(message),
            "{result}"
        );
        assert_eq!(command(&["plugin", "list"]).1, json!([]));
    }
    let (success, result) = command(&["plugin", "install", "soft"]);
    assert!(success, "{result}");
    assert!(result["message"].as_str().unwrap().contains("Warning"));
    assert!(
        command(&["plugin", "list"]).1[0]["errors"][0]
            .as_str()
            .unwrap()
            .contains("missing@first")
    );
    let installs = registry.join("installed_plugins.json");
    let prior: Value = serde_json::from_slice(&std::fs::read(&installs).unwrap()).unwrap();
    catalog("first", &["second", "third"], &entries);
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(settings_dir.join(".noa-code-settings.lock"))
        .unwrap();
    let lock = FileLock::try_exclusive(lock).unwrap();
    let (success, failure) = command(&["plugin", "install", "app", "--scope", "project"]);
    assert!(!success, "{failure}");
    assert!(
        failure["message"]
            .as_str()
            .unwrap()
            .contains("Cannot save plugin settings")
    );
    let after: Value = serde_json::from_slice(&std::fs::read(&installs).unwrap()).unwrap();
    assert_eq!(after, prior);
    drop(lock);
    let (success, result) = command(&["plugin", "install", "app", "--scope", "project"]);
    assert!(success, "{result}");
    assert!(
        result["message"]
            .as_str()
            .unwrap()
            .ends_with("(+ 2 dependencies: support, shared)")
    );
}
