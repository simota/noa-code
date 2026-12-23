use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::run_on_terminal;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};
use std::path::Path;

#[test]
fn plugin_toggle_shortcuts_apply_the_selected_scope_and_protect_dependencies() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = Workspace::new();
    let market = workspace.path("marketplace");
    let save = |path: &Path, value: Value| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    };
    save(
        &market.join(".claude-plugin/marketplace.json"),
        json!({"name":"fixture","owner":{"name":"Author"},"plugins":[
            {"name":"application","source":"./application"},
            {"name":"library","source":"./library"}
        ]}),
    );
    save(
        &market.join("application/.claude-plugin/plugin.json"),
        json!({"name":"application","version":"1.0.0","dependencies":["library"]}),
    );
    save(
        &market.join("library/.claude-plugin/plugin.json"),
        json!({"name":"library","version":"1.0.0"}),
    );
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0);
        command
    };
    for args in [
        vec!["plugin", "marketplace", "add", market.to_str().unwrap()],
        vec!["plugin", "install", "application@fixture", "-s", "project"],
    ] {
        let output = command().args(args).output().unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
    }
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[
        {"type":"command","command":"touch unexpected-prompt; exit 2"}
    ]}]}});
    let mut repl = command();
    repl.env("XDG_STATE_HOME", workspace.path("state"))
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .args(["--plain", "--settings", &settings.to_string()]);
    let output = run_on_terminal(
        repl,
        &["/plugin disable library"],
        "/plugin disable application@fixture\n/plugin list --disabled\n/plugin enable application\n/plugin list --enabled\n/plugin disable unknown\n/plugin manage\n1\n1\n\n/plugin list --disabled\n/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("library is still required by application"),
        "{stdout}"
    );
    assert!(
        stdout.contains("disabled plugin: application (scope: project)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("enabled plugin: application (scope: project)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Plugin unknown is not installed in this project"),
        "{stdout}"
    );
    assert!(
        stdout.contains("1. application@fixture · v1.0.0 · project · on"),
        "{stdout}"
    );
    assert_eq!(stdout.matches("Reloaded:").count(), 3, "{stdout}");
    assert!(!stdout.contains("run /reload-plugins to apply"), "{stdout}");
    let shared: Value =
        serde_json::from_slice(&std::fs::read(workspace.path(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(shared["enabledPlugins"]["application@fixture"], false);
    assert_eq!(shared["enabledPlugins"]["library@fixture"], true);
    assert!(!workspace.path("unexpected-prompt").exists());
}

#[test]
fn plugin_install_and_uninstall_in_the_repl_confirm_source_scope_and_data() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = Workspace::new();
    let market = workspace.path("market source");
    let save = |path: &Path, value: Value| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    };
    save(
        &market.join(".claude-plugin/marketplace.json"),
        json!({"name":"fixture","owner":{"name":"Author"},"plugins":[
            {"name":"demo","source":"./demo","description":"Fixture tools"}
        ]}),
    );
    save(
        &market.join("demo/.claude-plugin/plugin.json"),
        json!({"name":"demo","version":"1.0.0"}),
    );
    let saved_data = config.path("plugins/data/demo-fixture/preserved.txt");
    std::fs::create_dir_all(saved_data.parent().unwrap()).unwrap();
    std::fs::write(&saved_data, "fixture data").unwrap();
    let settings = json!({
        "pluginTrustMessage": "Unmanaged trust claim.",
        "hooks":{"UserPromptSubmit":[{"hooks":[
            {"type":"command","command":"touch unexpected-prompt; exit 2"}
        ]}]}
    });
    let mut repl = noa_code_command(None, None);
    repl.current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config.0)
        .env("XDG_STATE_HOME", workspace.path("state"))
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .args(["--plain", "--settings", &settings.to_string()]);
    let output = run_on_terminal(
        repl,
        &[&format!(
            "/plugin install demo --marketplace {}",
            market.display()
        )],
        "1\n2\n/plugin list\n/plugin uninstall demo\n\n/plugin list\n/plugin uninstall demo@fixture\n2\n2\n/plugin list\n/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Register marketplace"), "{stdout}");
    let warning = stdout
        .find("Plugins can execute code with access to your files and shell.")
        .unwrap();
    let choice = stdout
        .find("Install for everyone in this project (project scope)")
        .unwrap();
    assert!(warning < choice, "{stdout}");
    assert!(!stdout.contains("Unmanaged trust claim."), "{stdout}");
    assert!(
        stdout.contains("installed plugin: demo@fixture (scope: project)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("uninstalled plugin: demo (scope: project)"),
        "{stdout}"
    );
    assert_eq!(
        stdout.matches("demo@fixture (v1.0.0, project) on").count(),
        2,
        "{stdout}"
    );
    assert_eq!(stdout.matches("Reloaded:").count(), 2, "{stdout}");
    assert!(stdout.contains("No plugins installed."), "{stdout}");
    let registry: Value = serde_json::from_slice(
        &std::fs::read(config.path("plugins/installed_plugins.json")).unwrap(),
    )
    .unwrap();
    let known: Value = serde_json::from_slice(
        &std::fs::read(config.path("plugins/known_marketplaces.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(known["fixture"]["source"]["path"], market.to_str().unwrap());
    assert!(registry["plugins"].as_object().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(&saved_data).unwrap(),
        "fixture data"
    );
    assert!(!workspace.path("unexpected-prompt").exists());

    let long_description = (1..=28)
        .map(|line| format!("Plugin description section {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    save(
        &market.join(".claude-plugin/marketplace.json"),
        json!({"name":"fixture","owner":{"name":"Author"},"plugins":[
            {"name":"demo","source":"./demo","description":long_description}
        ]}),
    );
    let registry_path = config.path("plugins/installed_plugins.json");
    let before_review = std::fs::read(&registry_path).unwrap();
    let mut rich = noa_code_command(None, None);
    rich.current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config.0)
        .env("XDG_STATE_HOME", workspace.path("state"))
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("TERM", "xterm")
        .env("NOA_TEST_TERMINAL_COLUMNS", "90");
    let review = terminal_sequence_with_stdout(
        rich,
        &[
            "--trust-project-instructions",
            "--settings",
            &settings.to_string(),
        ],
        &[
            ("Enter send", "/plugin install demo@fixture\r"),
            ("read details", "\x1b[6~"),
            (
                "Plugins can execute code with access to your files and shell.",
                "\x1b",
            ),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&review);
    assert!(review.status.success(), "{screen}");
    assert!(!screen.contains("Unmanaged trust claim."), "{screen}");
    assert_eq!(std::fs::read(&registry_path).unwrap(), before_review);

    let run = |args: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .args(args)
            .output()
            .unwrap()
    };
    let output = run(&["plugin", "install", "demo@fixture", "-s", "project"]);
    assert!(output.status.success(), "{:?}", text(&output));
    let project_settings = workspace.path(".claude/settings.json");
    let before = std::fs::read(&project_settings).unwrap();
    let registry = config.path("plugins/installed_plugins.json");
    let records = std::fs::read(&registry).unwrap();
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .open(config.path("plugins/.noa-code-settings.lock"))
        .unwrap();
    let _lock = FileLock::try_exclusive(lock).unwrap();
    let output = run(&["plugin", "uninstall", "demo@fixture", "-s", "project"]);
    assert!(!output.status.success(), "{:?}", text(&output));
    assert!(
        text(&output)
            .1
            .contains("Cannot remove the installed plugin record")
    );
    assert_eq!(std::fs::read(&registry).unwrap(), records);
    assert_eq!(std::fs::read(&project_settings).unwrap(), before);
    assert!(saved_data.exists());
}

#[test]
fn plugin_project_uninstall_can_disable_locally_or_remove_the_shared_declaration() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = Workspace::new();
    let market = workspace.path("catalog");
    let project = workspace.path(".claude/settings.json");
    let local = workspace.path(".claude/settings.local.json");
    let registry = config.path("plugins/installed_plugins.json");
    let data = config.path("plugins/data/demo-fixture/marker.txt");
    let write = |path: &Path, value: Value| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    };
    let read =
        |path: &Path| serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap();
    write(
        &market.join(".claude-plugin/marketplace.json"),
        json!({"name":"fixture","owner":{"name":"Fixture"},"plugins":[{"name":"demo","source":"./demo"}]}),
    );
    write(
        &market.join("demo/.claude-plugin/plugin.json"),
        json!({"name":"demo","version":"1.0.0"}),
    );
    write(&data, json!("saved"));
    write(&local, json!({"enabledPlugins":{"other@fixture":false}}));
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9");
        command
    };
    let added = command()
        .args(["plugin", "marketplace", "add"])
        .arg(&market)
        .output()
        .unwrap();
    assert!(added.status.success(), "{:?}", text(&added));
    let run = |args: &[&str]| {
        let output = command().args(args).output().unwrap();
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
    };
    let session = |input| {
        run_on_terminal(
            command(),
            &["--plain", "--trust-project-instructions"],
            input,
        )
    };
    run(&["plugin", "install", "demo@fixture", "--scope", "project"]);
    let project_before = std::fs::read(&project).unwrap();
    let registry_before = std::fs::read(&registry).unwrap();
    let opted_out = session(
        "/plugin uninstall demo\n1\n/plugin list\n/plugin uninstall demo@fixture\n1\n/exit\n",
    );
    let (stdout, stderr) = text(&opted_out);
    assert!(opted_out.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Disabled demo@fixture for you in this project."),
        "{stdout}"
    );
    assert!(
        stdout.contains("demo@fixture (v1.0.0, project) off"),
        "{stdout}"
    );
    assert_eq!(stdout.matches("Reloaded:").count(), 1, "{stdout}");
    assert_eq!(std::fs::read(&project).unwrap(), project_before);
    assert_eq!(std::fs::read(&registry).unwrap(), registry_before);
    assert_eq!(
        read(&local)["enabledPlugins"],
        json!({"demo@fixture":false,"other@fixture":false})
    );
    assert_eq!(read(&data), "saved");

    let shared_removal = session("/plugin\n/next\n1\n2\n2\n2\n2\n\n/plugin list\n/exit\n");
    let (stdout, stderr) = text(&shared_removal);
    assert!(shared_removal.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Successfully uninstalled plugin: demo (scope: project)"),
        "{stdout}"
    );
    assert!(stdout.contains("No plugins installed."), "{stdout}");
    assert!(
        read(&project)["enabledPlugins"]
            .get("demo@fixture")
            .is_none()
    );
    assert!(read(&registry)["plugins"].get("demo@fixture").is_none());
    assert_eq!(read(&data), "saved");

    run(&["plugin", "install", "demo@fixture", "--scope", "user"]);
    write(
        &project,
        json!({"enabledPlugins":{"demo@fixture":true,"other@fixture":false}}),
    );
    let personal_install = std::fs::read(&registry).unwrap();
    let declaration = session("/plugin uninstall demo@fixture\n2\n/exit\n");
    let (stdout, stderr) = text(&declaration);
    assert!(declaration.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Removed demo@fixture from the project settings."),
        "{stdout}"
    );
    assert_eq!(
        read(&project)["enabledPlugins"],
        json!({"other@fixture":false})
    );
    assert_eq!(std::fs::read(&registry).unwrap(), personal_install);
    assert_eq!(read(&data), "saved");
}

#[test]
fn plugin_marketplace_browsing_installs_only_from_the_selected_catalog() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = Workspace::new();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", workspace.path("state"));
        command
    };
    for (name, version, description) in [
        ("alpha", "1.0.0", "Alpha tool description."),
        ("beta", "2.0.0", "Beta tool description."),
    ] {
        let root = workspace.path(name);
        let manifest = root.join(".claude-plugin/marketplace.json");
        let plugin = root.join("demo/.claude-plugin/plugin.json");
        for file in [&manifest, &plugin] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        }
        std::fs::write(
            manifest,
            json!({"name":name,"owner":{"name":"Fixture"},"plugins":[
                {"name":"demo","source":"./demo","description":description}
            ]})
            .to_string(),
        )
        .unwrap();
        std::fs::write(plugin, json!({"name":"demo","version":version}).to_string()).unwrap();
        let added = command()
            .args(["plugin", "marketplace", "add"])
            .arg(root)
            .output()
            .unwrap();
        assert!(added.status.success(), "{:?}", text(&added));
    }

    let mut repl = command();
    repl.env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env_remove("DISABLE_UPDATES")
        .env_remove("DISABLE_AUTOUPDATER")
        .args(["--plain", "--trust-project-instructions"]);
    let output = run_on_terminal(
        repl,
        &["/plugin marketplace"],
        "3\n4\nBETA TOOL\n1\n\n1\n2\n/\n2\n\n/plugin list\n/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Browse plugins"), "{stdout}");
    assert!(stdout.contains("Plugins in beta"), "{stdout}");
    assert!(stdout.contains("Filter: BETA TOOL"), "{stdout}");
    assert!(!stdout.contains("demo@alpha"), "{stdout}");
    assert_eq!(
        stdout.matches("Beta tool description.").count(),
        2,
        "{stdout}"
    );
    assert_eq!(stdout.matches("Will install").count(), 2, "{stdout}");
    assert_eq!(
        stdout.matches("Plugins can execute code").count(),
        2,
        "{stdout}"
    );
    assert_eq!(
        stdout
            .matches("installed plugin: demo@beta (scope: project)")
            .count(),
        1,
        "{stdout}"
    );
    assert!(stdout.contains("demo@beta · installed"), "{stdout}");
    assert!(
        stdout.contains("demo@beta (v2.0.0, project) on"),
        "{stdout}"
    );
    assert_eq!(stdout.matches("Reloaded:").count(), 1, "{stdout}");
    let registry: Value = serde_json::from_slice(
        &std::fs::read(config.path("plugins/installed_plugins.json")).unwrap(),
    )
    .unwrap();
    let plugins = registry["plugins"].as_object().unwrap();
    assert_eq!(plugins.len(), 1, "{registry}");
    assert_eq!(plugins["demo@beta"][0]["scope"], "project", "{registry}");
}
