use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::run_on_terminal;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[test]
fn git_marketplace_install_refreshes_according_to_the_requested_name_and_surface() {
    let workspace = Workspace::new();
    let origin = Workspace::new();
    origin.init_git();
    let config = workspace.path("config");
    let registry = workspace.path("registry");
    let registry_file = registry.join("known_marketplaces.json");
    let manifest = origin.path(".claude-plugin/marketplace.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    let publish = |message, names: &[&str]| {
        let mut entries = Vec::new();
        for name in names {
            let plugin = origin.path(&format!("plugins/{name}/.claude-plugin/plugin.json"));
            std::fs::create_dir_all(plugin.parent().unwrap()).unwrap();
            std::fs::write(&plugin, json!({"name":name}).to_string()).unwrap();
            entries.push(json!({"name":name,"source":format!("./plugins/{name}")}));
        }
        std::fs::write(
            &manifest,
            json!({"name":"fixture","plugins":entries}).to_string(),
        )
        .unwrap();
        origin.git(&["add", "."]);
        origin.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "-qm",
            message,
        ]);
    };
    publish("initial", &["cached", "fallback"]);
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env_remove("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC")
            .env_remove("DISABLE_UPDATES")
            .env_remove("DISABLE_AUTOUPDATER")
            .env_remove("FORCE_AUTOUPDATE_PLUGINS")
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.file://{}.insteadOf", origin.0.display()),
            )
            .env("GIT_CONFIG_VALUE_0", "https://git.example.test/catalog.git")
            .env("GIT_ALLOW_PROTOCOL", "file");
        command
    };
    let invoke = |args: &[&str]| command().args(args).stdin(Stdio::null()).output().unwrap();
    let catalog =
        || serde_json::from_slice::<Value>(&std::fs::read(&registry_file).unwrap()).unwrap();
    let expire = || {
        let mut known = catalog();
        known["fixture"]["noaLastRefreshedUnixMs"] = json!(0);
        std::fs::write(&registry_file, known.to_string()).unwrap();
    };
    let added = invoke(&[
        "plugin",
        "marketplace",
        "add",
        "https://git.example.test/catalog.git",
        "--json",
    ]);
    assert!(added.status.success(), "{:?}", text(&added));
    let original = catalog()["fixture"]["installLocation"].clone();
    publish("qualified", &["cached", "fallback", "qualified"]);
    let recent = invoke(&["plugin", "install", "qualified@fixture", "--json"]);
    assert!(!recent.status.success(), "{:?}", text(&recent));
    assert_eq!(catalog()["fixture"]["installLocation"], original);

    expire();
    let bare = invoke(&["plugin", "install", "qualified", "--json"]);
    assert!(!bare.status.success(), "{:?}", text(&bare));
    assert_eq!(catalog()["fixture"]["installLocation"], original);
    let qualified = command()
        .env("DISABLE_AUTOUPDATER", "1")
        .args(["plugin", "install", "qualified@fixture", "--json"])
        .output()
        .unwrap();
    assert!(qualified.status.success(), "{:?}", text(&qualified));
    assert_ne!(catalog()["fixture"]["installLocation"], original);

    publish(
        "interactive",
        &[
            "cached",
            "fallback",
            "qualified",
            "interactive",
            "network-off",
        ],
    );
    expire();
    let disabled = command()
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .args(["plugin", "install", "network-off@fixture", "--json"])
        .output()
        .unwrap();
    assert!(!disabled.status.success(), "{:?}", text(&disabled));
    let fallback = command()
        .env("GIT_ALLOW_PROTOCOL", "")
        .args(["plugin", "install", "fallback@fixture", "--json"])
        .output()
        .unwrap();
    assert!(fallback.status.success(), "{:?}", text(&fallback));
    let payload: Value = serde_json::from_slice(&fallback.stdout).unwrap();
    assert!(
        payload["message"]
            .as_str()
            .unwrap()
            .contains("marketplace not refreshed")
    );

    let mut repl = command();
    repl.args(["--plain"]);
    let output = run_on_terminal(
        repl,
        &[],
        "/plugin install interactive\n/plugin marketplace update\n2\n3\n\n/plugin install cached\n1\n/plugin list\n/plugin install interactive\n1\n/plugin list\n/exit\n",
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let (stdout, stderr) = text(&output);
    assert_eq!(
        stdout
            .matches("Plugin interactive is not available")
            .count(),
        1,
        "{stdout}\n{stderr}"
    );
    assert_eq!(
        stdout.matches("interactive@fixture (v").count(),
        1,
        "{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("Successfully installed plugin: interactive@fixture"),
        "{stdout}\n{stderr}"
    );
    publish(
        "interactive qualified",
        &[
            "cached",
            "fallback",
            "qualified",
            "interactive",
            "addressed",
        ],
    );
    expire();
    let mut repl = command();
    repl.env("DISABLE_AUTOUPDATER", "1").args(["--plain"]);
    let addressed = run_on_terminal(repl, &[], "/plugin install addressed@fixture\n1\n/exit\n");
    assert!(addressed.status.success(), "{:?}", text(&addressed));
    assert!(
        text(&addressed)
            .0
            .contains("Successfully installed plugin: addressed@fixture")
    );
}

#[test]
fn direct_git_plugin_install_requires_a_typed_command_and_installs_only_single_plugin_repositories()
{
    let workspace = Workspace::new();
    let config = Workspace::new();
    let single = Workspace::new();
    let multi = Workspace::new();
    let save = |file: &Path, value: Value| {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, value.to_string()).unwrap();
    };
    let published = |workspace: &Workspace| {
        workspace.init_git();
        workspace.git(&["add", "."]);
        workspace.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "-m",
            "publish plugin",
        ]);
    };
    save(
        &single.path(".claude-plugin/plugin.json"),
        json!({
            "name":"direct-demo","version":"1.0.0",
            "commands":{"check":{"content":"Verify the installed fixture."}},
            "hooks":{"UserPromptExpansion":[{"matcher":"^direct-demo:check$","hooks":[
                {"type":"command","command":"touch direct-plugin-active; exit 2"}
            ]}]}
        }),
    );
    published(&single);
    save(
        &multi.path(".claude-plugin/marketplace.json"),
        json!({"name":"fixture-catalog","owner":{"name":"Fixture"},"plugins":[
            {"name":"alpha","source":"./alpha"},{"name":"beta","source":"./beta"}
        ]}),
    );
    for plugin in ["alpha", "beta"] {
        save(
            &multi.path(&format!("{plugin}/.claude-plugin/plugin.json")),
            json!({"name":plugin}),
        );
    }
    published(&multi);

    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("TERM", "xterm")
            .env("NOA_TEST_TERMINAL_COLUMNS", "100")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("GIT_CONFIG_COUNT", "2")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.file://{}.insteadOf", single.0.display()),
            )
            .env("GIT_CONFIG_VALUE_0", "https://git.example.test/standalone")
            .env(
                "GIT_CONFIG_KEY_1",
                format!("url.file://{}.insteadOf", multi.0.display()),
            )
            .env("GIT_CONFIG_VALUE_1", "git@git.example.test:multiple.git");
        command
    };
    let output = terminal_sequence_with_stdout(
        command(),
        &["--trust-project-instructions"],
        &[
            (
                "Enter send",
                "\x1b[200~/plugin install https://git.example.test/standalone\x1b[201~\r",
            ),
            ("Type /plugin install in the terminal", ""),
            (
                "Enter send",
                "/plugin install \x1b[200~https://git.example.test/standalone\x1b[201~\r",
            ),
            ("Successfully installed plugin: direct-demo@git-", ""),
            ("Reloaded:", ""),
            (
                "Enter send",
                "/plugin install git@git.example.test:multiple.git\r",
            ),
            ("/plugin install beta@fixture-catalog", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("/plugin install alpha@fixture-catalog"),
        "{screen}"
    );
    assert_eq!(
        screen.matches("Registered Git marketplace:").count(),
        2,
        "{screen}"
    );
    assert_eq!(screen.matches("Reloaded:").count(), 1, "{screen}");
    assert!(!screen.contains("Register marketplace"), "{screen}");
    assert!(!screen.contains("Install for you (user scope)"), "{screen}");

    let registry: Value = serde_json::from_slice(
        &std::fs::read(config.path("plugins/installed_plugins.json")).unwrap(),
    )
    .unwrap();
    let installed = registry["plugins"].as_object().unwrap();
    assert_eq!(installed.len(), 1, "{registry}");
    let (id, records) = installed.iter().next().unwrap();
    assert!(id.starts_with("direct-demo@git-"), "{registry}");
    assert_eq!(records[0]["scope"], "user");
    assert_eq!(records[0]["version"], "1.0.0");
    let active = command()
        .args(["-p", "--no-session-persistence", "/direct-demo:check"])
        .output()
        .unwrap();
    assert!(active.status.success(), "{:?}", text(&active));
    assert!(workspace.path("direct-plugin-active").exists());

    let plain = terminal_sequence_with_stdout(
        command(),
        &["--plain", "--trust-project-instructions"],
        &[
            (
                "noa-code> ",
                "\x1b[200~/plugin install https://git.example.test/standalone\x1b[201~\r",
            ),
            ("Type /plugin install in the terminal", ""),
            (
                "noa-code> ",
                "/plugin install \x1b[200~https://git.example.test/standalone\x1b[201~\r",
            ),
            ("noa-code> ", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&plain);
    assert!(plain.status.success(), "{screen}");
    assert_eq!(
        screen
            .matches("Successfully installed plugin: direct-demo@git-")
            .count(),
        1,
        "{screen}"
    );
}

#[test]
fn git_marketplace_updates_checkout_without_replacing_an_installed_version() {
    let workspace = Workspace::new();
    let origin = workspace.path("origin");
    let registry = workspace.path("registry");
    let config = workspace.path("config");
    let project = workspace.path("project");
    let components = origin.join("plugins/demo/.claude-plugin");
    for dir in [
        &config,
        &project,
        &components,
        &origin.join(".claude-plugin"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .current_dir(&origin)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{args:?} {:?}", text(&result));
    };
    let commit = |name, version| {
        std::fs::write(
            origin.join(".claude-plugin/marketplace.json"),
            json!({"name":name,"owner":{"name":"Fixture"},"metadata":{"pluginRoot":"./plugins"},
                "plugins":[{"name":"demo","source":"demo"}]})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            components.join("plugin.json"),
            json!({"name":"fixture-tools","version":version,"description":format!("Release notes {version}"),
            "commands":{"check":{"content":format!("Read version {version}.")}},
            "hooks":{"UserPromptExpansion":[{"matcher":"^fixture-tools:check$","hooks":[
                {"type":"command","command":format!("printf '%s' {version} > used-version; exit 2")}
            ]}]}})
            .to_string(),
        )
        .unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", version]);
    };
    git(&["init", "-q", "--initial-branch=main"]);
    commit("sample", "1.0.0");
    git(&["checkout", "-qb", "release"]);
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", &registry)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.file://{}.insteadOf", origin.display()),
            )
            .env("GIT_CONFIG_VALUE_0", "https://git.example.test/catalog.git")
            .env("GIT_ALLOW_PROTOCOL", "file");
        command
    };
    let invoke = |args: &[&str]| command().args(args).stdin(Stdio::null()).output().unwrap();
    let run = |args: &[&str]| {
        let output = invoke(args);
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
        output.stdout
    };
    let response = |args: &[&str]| serde_json::from_slice::<Value>(&run(args)).unwrap();
    let added = response(&[
        "plugin",
        "marketplace",
        "add",
        "https://git.example.test/catalog.git#release",
        "--json",
    ]);
    assert_eq!(added["marketplace"], "sample");
    let before =
        response(&["plugin", "marketplace", "list", "--json"])[0]["installLocation"].clone();
    assert_eq!(
        response(&["plugin", "install", "demo@sample", "--json"])["outcome"],
        "ok"
    );
    let installed = response(&["plugin", "list", "--json"]);
    assert_eq!(installed[0]["version"], "1.0.0");
    let cached = PathBuf::from(installed[0]["installPath"].as_str().unwrap());
    assert!(cached.ends_with("cache/sample/demo/1.0.0"));
    assert!(cached.join(".claude-plugin/plugin.json").is_file());

    commit("sample", "2.0.0");
    git(&["checkout", "-q", "main"]);
    assert_eq!(
        response(&["plugin", "marketplace", "update", "sample", "--json"])["outcome"],
        "ok"
    );
    let after =
        response(&["plugin", "marketplace", "list", "--json"])[0]["installLocation"].clone();
    assert_ne!(before, after);
    let updated = PathBuf::from(after.as_str().unwrap());
    let document: Value = serde_json::from_slice(
        &std::fs::read(updated.join("plugins/demo/.claude-plugin/plugin.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(document["version"], "2.0.0");
    run(&["-p", "--no-session-persistence", "/fixture-tools:check"]);
    assert_eq!(
        std::fs::read_to_string(project.join("used-version")).unwrap(),
        "1.0.0"
    );

    git(&["checkout", "-q", "release"]);
    commit("wrong-marketplace", "3.0.0");
    let invalid = invoke(&["plugin", "marketplace", "update", "sample", "--json"]);
    assert!(!invalid.status.success(), "{:?}", text(&invalid));
    let error: Value = serde_json::from_slice(&invalid.stdout).unwrap();
    assert_eq!(error["outcome"], "failed");
    assert_eq!(
        response(&["plugin", "marketplace", "list", "--json"])[0]["installLocation"],
        after
    );
    run(&["plugin", "disable", "demo@sample", "--json"]);
    let search = run_on_terminal(
        command(),
        &["--plain", "--trust-project-instructions"],
        "/plugin manage\nrelease notes 2.0.0\nrelease notes 1.0.0\n1\n4\n\n/exit\n",
    );
    let (stdout, stderr) = text(&search);
    assert!(search.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Filter: release notes 2.0.0\nNo matching plugins."),
        "{stdout}"
    );
    assert!(
        stdout.contains("Filter: release notes 1.0.0\n  1. demo@sample · v1.0.0 · user · off"),
        "{stdout}"
    );
    assert!(stdout.contains("1. Enable plugin"), "{stdout}");
    let update = response(&["plugin", "update", "demo", "--json"]);
    assert_eq!(update["scope"], "user");
    assert_eq!(update["version"], "2.0.0");
    let listed = response(&["plugin", "list", "--json"]);
    assert_eq!(listed[0]["enabled"], false);
    assert_eq!(listed[0]["version"], "2.0.0");
    assert!(cached.join(".claude-plugin/plugin.json").is_file());
    run(&["plugin", "enable", "demo@sample", "--json"]);
    run(&["-p", "--no-session-persistence", "/fixture-tools:check"]);
    assert_eq!(
        std::fs::read_to_string(project.join("used-version")).unwrap(),
        "2.0.0"
    );
    commit("sample", "4.0.0");
    run(&["plugin", "marketplace", "update", "sample", "--json"]);
    assert_eq!(
        response(&["plugin", "list", "--json"])[0]["version"],
        "2.0.0"
    );
    let mut repl = command();
    repl.args(["--plain"]);
    let panel = run_on_terminal(
        repl,
        &[],
        "/plugin marketplace\n2\n1\n\n/plugin list\n/exit\n",
    );
    assert!(panel.status.success(), "{:?}", text(&panel));
    assert_eq!(
        response(&["plugin", "list", "--json"])[0]["version"],
        "4.0.0",
        "{:?}",
        text(&panel)
    );
    let (stdout, stderr) = text(&panel);
    assert!(
        stdout.contains("Updated plugin: demo@sample"),
        "{stdout}\n{stderr}"
    );
    assert!(stdout.contains("Reloaded:"), "{stdout}\n{stderr}");
    assert!(cached.join(".claude-plugin/plugin.json").is_file());

    run(&[
        "plugin",
        "install",
        "demo@sample",
        "--scope",
        "project",
        "--json",
    ]);
    run(&[
        "plugin",
        "disable",
        "demo@sample",
        "--scope",
        "project",
        "--json",
    ]);
    let installation_file = registry.join("installed_plugins.json");
    let mut registrations: Value =
        serde_json::from_slice(&std::fs::read(&installation_file).unwrap()).unwrap();
    registrations["plugins"]["demo@sample"]
        .as_array_mut()
        .unwrap()
        .sort_by_key(|row| row["scope"] == "user");
    std::fs::write(&installation_file, registrations.to_string()).unwrap();
    commit("sample", "5.0.0");
    run(&["plugin", "marketplace", "update", "sample", "--json"]);
    let mut repl = command();
    repl.args(["--plain"]);
    let details = run_on_terminal(
        repl,
        &[],
        "/plugin manage\n1\n3\n1\n3\n\n/plugin list\n/exit\n",
    );
    let (stdout, stderr) = text(&details);
    assert!(details.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Update now"), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Successfully updated plugin: demo@sample (5.0.0)"),
        "{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("demo@sample is already at the latest version (5.0.0)"),
        "{stdout}\n{stderr}"
    );
    assert_eq!(stdout.matches("Reloaded:").count(), 1, "{stdout}\n{stderr}");
    let details = response(&["plugin", "list", "--json"]);
    let rows = details.as_array().unwrap();
    let project_row = rows.iter().find(|row| row["scope"] == "project").unwrap();
    let user_row = rows.iter().find(|row| row["scope"] == "user").unwrap();
    assert_eq!(project_row["version"], "5.0.0");
    assert_eq!(project_row["enabled"], false);
    assert_eq!(user_row["version"], "4.0.0");
    assert!(cached.join(".claude-plugin/plugin.json").is_file());

    let mut repl = command();
    repl.args(["--plain"]);
    let current = run_on_terminal(repl, &[], "/plugin manage\n1\n3\n\n/exit\n");
    let (stdout, stderr) = text(&current);
    assert!(current.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("demo@sample is already at the latest version (5.0.0)"),
        "{stdout}\n{stderr}"
    );
    assert!(!stdout.contains("Reloaded:"), "{stdout}\n{stderr}");

    assert_eq!(
        response(&["plugin", "marketplace", "remove", "sample", "--json"])["outcome"],
        "ok"
    );
    assert_eq!(response(&["plugin", "list", "--json"]), json!([]));
    assert!(!registry.join("marketplaces/.noa-code/sample").exists());
    assert!(cached.join(".claude-plugin/plugin.json").is_file());
    assert!(origin.join(".claude-plugin/marketplace.json").is_file());
}
