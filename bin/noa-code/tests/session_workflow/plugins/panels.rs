use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::run_on_terminal;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Output, Stdio};

#[test]
fn plugin_panels_filter_by_name_and_description_and_keep_search_when_returning_from_details() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let market = workspace.path("catalog");
    let manifest = market.join(".claude-plugin/marketplace.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::write(
        &manifest,
        json!({"name":"catalog","owner":{"name":"Fixture"},"plugins":[
            {"name":"alpha","source":"./alpha","description":"Lint helper"},
            {"name":"beta","source":"./beta","description":"Änderungen sichten"},
            {"name":"gamma","source":"./gamma","description":"Other tools"}
        ]})
        .to_string(),
    )
    .unwrap();
    for name in ["alpha", "beta", "gamma"] {
        let plugin = market.join(name).join(".claude-plugin/plugin.json");
        std::fs::create_dir_all(plugin.parent().unwrap()).unwrap();
        let mut manifest = json!({"name":name,"version":"1.0.0"});
        if name == "beta" {
            manifest["description"] = json!("Deployment support");
        }
        std::fs::write(plugin, manifest.to_string()).unwrap();
    }
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("TERM", "xterm")
            .env("NOA_TEST_TERMINAL_COLUMNS", "90");
        command
    };
    let added = command()
        .args(["plugin", "marketplace", "add"])
        .arg(market)
        .output()
        .unwrap();
    assert!(added.status.success(), "{:?}", text(&added));
    let plain = run_on_terminal(
        command(),
        &["--plain", "--trust-project-instructions"],
        "/plugin\nmissing\n1\nSICHTEN ÄNDERUNGEN\n1\n\n\n/exit\n",
    );
    let (stdout, stderr) = text(&plain);
    assert!(plain.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("No matching plugins."), "{stdout}");
    assert_eq!(
        stdout
            .matches("Filter: SICHTEN ÄNDERUNGEN\n  1. beta@catalog")
            .count(),
        2,
        "{stdout}"
    );
    assert_eq!(
        stdout.matches("Plugins can execute code").count(),
        1,
        "{stdout}"
    );
    assert!(stdout.contains("Änderungen sichten"), "{stdout}");
    assert!(!stdout.contains("Lint helper"), "{stdout}");

    let rich = terminal_sequence_with_stdout(
        command(),
        &["--trust-project-instructions"],
        &[
            ("Enter send", "/plugin\r"),
            ("Type to filter by name or description", "missing\r"),
            (
                "Filter: missing\r\nNo matching plugins.",
                "\x7f\x7f\x7f\x7f\x7f\x7f\x7fbeta\r",
            ),
            ("Änderungen sichten", "\x1b"),
            ("Filter: beta\r\n> beta@catalog", "\x1b"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&rich);
    assert!(rich.status.success(), "{screen}");
    assert!(screen.contains("Änderungen sichten"), "{screen}");
    assert!(!screen.contains("Lint helper"), "{screen}");
    assert!(!config.path("plugins/installed_plugins.json").exists());

    for args in [
        ["plugin", "install", "alpha@catalog"],
        ["plugin", "install", "beta@catalog"],
        ["plugin", "disable", "beta@catalog"],
    ] {
        let edit = command().args(args).output().unwrap();
        assert!(edit.status.success(), "{args:?} {:?}", text(&edit));
    }
    let plain = run_on_terminal(
        command(),
        &["--plain", "--trust-project-instructions"],
        "/plugin manage\nSICHTEN ÄNDERUNGEN\n1\n1\n\n/plugin list\n/exit\n",
    );
    let (stdout, stderr) = text(&plain);
    assert!(plain.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Filter: SICHTEN ÄNDERUNGEN\n  1. beta@catalog · v1.0.0 · user · off"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Filter: SICHTEN ÄNDERUNGEN\n  1. beta@catalog · v1.0.0 · user · on"),
        "{stdout}"
    );
    assert!(
        stdout.contains("beta@catalog (v1.0.0, user) on"),
        "{stdout}"
    );

    let invalid = workspace.path("invalid");
    let invalid_manifest = invalid.join(".claude-plugin/plugin.json");
    std::fs::create_dir_all(invalid_manifest.parent().unwrap()).unwrap();
    std::fs::write(invalid_manifest, "{").unwrap();
    let rich = terminal_sequence_with_stdout(
        command(),
        &[
            "--trust-project-instructions",
            "--plugin-dir",
            invalid.to_str().unwrap(),
        ],
        &[
            ("Enter send", "/plugin\r"),
            ("Type to filter by name or description", "gamma"),
            ("Filter: gamma\r\n> gamma@catalog", "\t"),
            ("Discover · [Installed] · Marketplaces · Errors", "f"),
            ("Filter: f\r\nNo matching plugins.", "\x7f"),
            ("> alpha@catalog", "\x1b[B"),
            ("> beta@catalog · v1.0.0 · user · on", "f"),
            ("> beta@catalog · v1.0.0 · user · on · favorite", " "),
            ("> Disabled plugins (1) · expand", "\r"),
            ("> Disabled plugins (1) · collapse", "\x1b[B"),
            ("> beta@catalog · v1.0.0 · user · off · favorite", " "),
            ("> beta@catalog · v1.0.0 · user · on · favorite", "\t"),
            ("Discover · Installed · [Marketplaces] · Errors", "\x1b[Z"),
            ("Discover · [Installed] · Marketplaces · Errors", ""),
            ("> beta@catalog", "LINT HELPER\r"),
            ("Disable plugin", "\x1b"),
            ("Filter: LINT HELPER\r\n> alpha@catalog", "\x1b[B "),
            (
                "Filter: LINT HELPER\r\n> alpha@catalog · v1.0.0 · user · off",
                "\t",
            ),
            ("Discover · Installed · [Marketplaces] · Errors", "\t"),
            ("Discover · Installed · Marketplaces · [Errors]", "\r"),
            ("Plugin error\r\n", "\x1b"),
            ("Discover · Installed · Marketplaces · [Errors]", "\x1b[Z"),
            ("Discover · Installed · [Marketplaces] · Errors", "\x1b[Z"),
            ("Filter: LINT HELPER\r\n> alpha@catalog", "\x1b[Z"),
            ("Filter: gamma\r\n> gamma@catalog", "\r"),
            ("Install for you (user scope)", "\r"),
            (
                "No plugins available from your configured marketplaces.",
                "\x1b",
            ),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&rich);
    assert!(rich.status.success(), "{screen}");
    assert!(
        screen.contains(
            "\x1b[1malpha@catalog · v1.0.0 · user · on\x1b[22m\r\n> \x1b[7mDisable plugin\x1b[27m"
        ),
        "{screen}"
    );
    assert!(screen.contains("EOF while parsing an object"), "{screen}");
    assert_eq!(screen.matches("Reloaded:").count(), 1, "{screen}");
    let registry: Value = serde_json::from_slice(
        &std::fs::read(config.path("plugins/installed_plugins.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(registry["plugins"]["gamma@catalog"][0]["scope"], "user");

    let settings = config.path("settings.json");
    let installed = config.path("plugins/installed_plugins.json");
    let settings_before = std::fs::read(&settings).unwrap();
    let installed_before = std::fs::read(&installed).unwrap();
    let reopened = run_on_terminal(
        command(),
        &["--plain", "--trust-project-instructions"],
        "/plugin\n/next\n/favorite 3\n3\n/favorite 1\n3\n\n/exit\n",
    );
    let (stdout, stderr) = text(&reopened);
    assert!(reopened.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("1. beta@catalog · v1.0.0 · user · on · favorite\n  2. gamma@catalog · v1.0.0 · user · on\n  3. Disabled plugins (1) · expand"),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "1. beta@catalog · v1.0.0 · user · on\n  2. gamma@catalog · v1.0.0 · user · on\n  3. Disabled plugins (1) · collapse\n  4. alpha@catalog · v1.0.0 · user · off"
        ),
        "{stdout}"
    );
    assert!(stdout.contains("No plugin at that number."), "{stdout}");
    let (collapsed, _) = stdout
        .split_once("Disabled plugins (1) · collapse")
        .unwrap();
    assert!(!collapsed.contains("alpha@catalog"), "{stdout}");
    assert!(
        stdout.matches("Disabled plugins (1) · expand").count() >= 2,
        "{stdout}"
    );
    assert!(!stdout.contains("Reloaded:"), "{stdout}");
    assert_eq!(std::fs::read(settings).unwrap(), settings_before);
    assert_eq!(std::fs::read(installed).unwrap(), installed_before);

    let inline = workspace.path("read-only");
    let inline_manifest = inline.join(".claude-plugin/plugin.json");
    std::fs::create_dir_all(inline_manifest.parent().unwrap()).unwrap();
    std::fs::write(
        inline_manifest,
        r#"{"name":"read-only","description":"Session only"}"#,
    )
    .unwrap();
    let plain = run_on_terminal(
        command(),
        &[
            "--plain",
            "--trust-project-instructions",
            "--plugin-dir",
            inline.to_str().unwrap(),
        ],
        "/plugin\n/prev\n/prev\n/prev\nSession only\n/toggle 1\nLINT HELPER\n/toggle 0\n/toggle 1\n/prev\n\n/plugin list\n/exit\n",
    );
    let (stdout, stderr) = text(&plain);
    assert!(plain.status.success(), "{stdout}\n{stderr}");
    for line in [
        "No plugin errors.",
        "[Installed]",
        "[Marketplaces]",
        "[Errors]",
        "read-only@inline cannot be enabled or disabled in this session.",
        "No plugin at that number.",
        "Filter: LINT HELPER\n  1. alpha@catalog · v1.0.0 · user · off",
        "Filter: LINT HELPER\n  1. alpha@catalog · v1.0.0 · user · on",
        "beta@catalog (v1.0.0, user) on",
    ] {
        assert!(stdout.contains(line), "{stdout}");
    }
    assert_eq!(stdout.matches("Reloaded:").count(), 1, "{stdout}");
}

#[test]
fn plugin_marketplace_edits_in_the_repl_apply_removal_only_after_confirmation() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = Workspace::new();
    let market = workspace.path("market source");
    let manifest = market.join(".claude-plugin/marketplace.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::write(&manifest,
        r#"{"name":"fixture","owner":{"name":"Author"},"plugins":[{"name":"demo","source":"./demo"}]}"#,
    ).unwrap();
    let plugin = market.join("demo/.claude-plugin/plugin.json");
    std::fs::create_dir_all(plugin.parent().unwrap()).unwrap();
    std::fs::write(&plugin, r#"{"name":"demo","version":"1.0.0"}"#).unwrap();
    let data = config.path("plugins/data/demo-fixture/fixture.txt");
    std::fs::create_dir_all(data.parent().unwrap()).unwrap();
    std::fs::write(&data, "fixture").unwrap();
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[
        {"type":"command","command":"touch unexpected-prompt; exit 2"}
    ]}]}});
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0);
        command
    };
    let mut repl = command();
    repl.env("XDG_STATE_HOME", workspace.path("state"))
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .args(["--plain", "--settings", &settings.to_string()]);
    let output = run_on_terminal(
        repl,
        &["/plugin marketplace add ./market source"],
        "/plugin install demo\n2\n/plugins marketplace update fixture\n/plugin marketplace update\n2\n3\n2\n5\n\n/plugin market rm fixture\n\n/plugin list\n/plugin marketplace remove fixture\n1\n/plugin list\n/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Successfully added marketplace: fixture"));
    assert!(stdout.contains("Successfully updated marketplace: fixture"));
    assert!(stdout.contains("Turn auto-update on"));
    assert!(stdout.contains("Turn auto-update off"));
    assert!(stdout.contains("demo@fixture (v1.0.0, project) on"));
    assert_eq!(
        stdout
            .matches("Successfully removed marketplace: fixture")
            .count(),
        1,
        "{stdout}"
    );
    assert!(stdout.contains("Also uninstalled 1 plugin"), "{stdout}");
    assert!(stdout.contains("No plugins installed."), "{stdout}");
    assert_eq!(stdout.matches("Reloaded:").count(), 2, "{stdout}");
    assert!(manifest.is_file());
    assert!(plugin.is_file());
    assert!(!data.exists());
    assert!(!workspace.path("unexpected-prompt").exists());

    for args in [
        vec!["plugin", "marketplace", "add", "./market source"],
        vec!["plugin", "install", "demo@fixture"],
        vec!["plugin", "install", "demo@fixture", "-s", "project"],
    ] {
        let output = command().args(args).output().unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
    }
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .open(workspace.path(".claude/.noa-code-settings.lock"))
        .unwrap();
    let _lock = FileLock::try_exclusive(lock).unwrap();
    let watched = [
        config.path("settings.json"),
        config.path("plugins/installed_plugins.json"),
        config.path("plugins/known_marketplaces.json"),
        workspace.path(".claude/settings.json"),
    ];
    let before = watched.each_ref().map(|path| std::fs::read(path).unwrap());
    let output = command()
        .args(["plugin", "marketplace", "remove", "fixture"])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{:?}", text(&output));
    assert_eq!(
        watched.each_ref().map(|path| std::fs::read(path).unwrap()),
        before
    );
}

#[test]
fn plugin_configure_lists_and_updates_public_options_from_stdin_and_the_terminal() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let manifest = config.path("skills/profile/.claude-plugin/plugin.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::write(&manifest, json!({
        "name":"profile", "displayName":"Deployment profile",
        "userConfig":{
            "region":{"type":"string","title":"Region","description":"Target region","required":true,"options":["west","east"]},
            "enabled":{"type":"boolean","title":"Enabled","description":"Use profile"},
            "limit":{"type":"number","title":"Limit","description":"Maximum jobs","min":1,"default":3},
            "zones":{"type":"string","title":"Zones","description":"Target zones","multiple":true},
            "privateValue":{"type":"string","title":"Private option","description":"Fixture","sensitive":true,"default":"mock-hidden-default"}
        },
        "commands":{"example":{"content":"Show the profile."}}
    }).to_string()).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture");
        command
    };
    let run = |input: Option<&str>| {
        let mut command = command();
        command.args(["plugin", "configure", "profile@skills-dir", "--json"]);
        if let Some(input) = input {
            let mut child = command
                .arg("--values-stdin")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
            child.wait_with_output().unwrap()
        } else {
            command.output().unwrap()
        }
    };
    let value = |output: Output| {
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(!stdout.contains("mock-hidden-default"));
        serde_json::from_str::<Value>(&stdout).unwrap()
    };
    let initial = value(run(None));
    assert_eq!(initial["pluginId"], "profile@skills-dir");
    assert_eq!(initial["displayName"], "Deployment profile");
    assert_eq!(initial["configured"], json!([]));
    assert_eq!(initial["inputs"]["limit"], "");
    assert_eq!(initial["schema"]["limit"]["default"], 3);
    assert_eq!(initial["choices"]["region"], json!(["west", "east"]));
    assert!(!config.path("settings.json").exists());

    let saved = value(run(Some(
        r#"{"region":"east","enabled":"FALSE","limit":"4.5","zones":"one, two"}"#,
    )));
    assert_eq!(
        saved["saved"],
        json!(["enabled", "limit", "region", "zones"])
    );
    assert_eq!(saved["unconfigured"], json!(["privateValue"]));
    let read_settings = || std::fs::read(config.path("settings.json")).unwrap();
    let original = read_settings();
    for (wrong, option) in [
        (r#"{"region":"west","zones":"line1\nline2"}"#, Some("zones")),
        (
            r#"{"region":"west","privateValue":"mock-opaque-input"}"#,
            Some("privateValue"),
        ),
        (r#"{"region":"west","limit":"0"}"#, Some("limit")),
        (r#"{"region":"west","enabled":true}"#, None),
        (r#"{"region":"west","unknown":"value"}"#, None),
    ] {
        let output = run(Some(wrong));
        let (stdout, stderr) = text(&output);
        assert!(!output.status.success(), "{stdout}\n{stderr}");
        assert!(!stdout.contains("mock-opaque-input") && !stderr.contains("mock-opaque-input"));
        if let Some(option) = option {
            let report: Value = serde_json::from_str(&stdout).unwrap();
            assert_eq!(report["refused"]["option"], option);
        }
        assert_eq!(read_settings(), original);
    }

    let output = run_on_terminal(
        command(),
        &["--plain"],
        "/plugin configure profile@skills-dir\n3\n1\n5\n/exit\n",
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let stored: Value = serde_json::from_slice(&read_settings()).unwrap();
    assert_eq!(
        stored["pluginConfigs"]["profile@skills-dir"]["options"],
        json!({
            "enabled":false,"limit":4.5,"region":"west","zones":["one","two"]
        })
    );
    let current = value(run(None));
    assert_eq!(current["inputs"]["region"], "west");
    assert_eq!(current["inputs"]["enabled"], "false");
    assert_eq!(current["inputs"]["zones"], "one,two");
}
