use std::process::Command;

use serde_json::Value;

fn bin() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_noa-code"));
    for (key, _) in std::env::vars_os() {
        if let Some(name) = key.to_str()
            && (name.starts_with("CLAUDE") || name == "NOA_SURFACE_ID")
        {
            command.env_remove(key);
        }
    }
    command
}

#[test]
fn user_scope_servers_go_to_home_claude_json_unless_claude_config_dir_is_set() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let home = noa_code_tools::tempdir().unwrap();
    let override_dir = noa_code_tools::tempdir().unwrap();
    let add = |name: &str, config_dir: Option<&std::path::Path>| {
        let mut command = bin();
        command
            .env("HOME", home.path())
            .current_dir(workspace.path())
            .args(["mcp", "add", "-s", "user", name, "fixture-command"]);
        if let Some(dir) = config_dir {
            command.env("CLAUDE_CONFIG_DIR", dir);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let servers = |path: std::path::PathBuf| -> Value {
        serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap()["mcpServers"]
            .clone()
    };
    add("from-home", None);
    add("from-override", Some(override_dir.path()));
    let in_home = servers(home.path().join(".claude.json"));
    assert!(in_home.get("from-home").is_some());
    assert!(in_home.get("from-override").is_none());
    let in_override = servers(override_dir.path().join(".claude.json"));
    assert!(in_override.get("from-override").is_some());
    assert!(in_override.get("from-home").is_none());
    assert!(!home.path().join(".claude/.claude.json").exists());
}

#[test]
fn mcp_oauth_callback_port_env_sets_port_and_cli_flag_overrides_it() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let config = noa_code_tools::tempdir().unwrap();
    let env_port = bin()
        .env("CLAUDE_CONFIG_DIR", config.path())
        .env("MCP_OAUTH_CALLBACK_PORT", "49153")
        .current_dir(workspace.path())
        .args([
            "mcp",
            "add",
            "-s",
            "user",
            "-t",
            "http",
            "env-port",
            "https://example.invalid/mcp",
        ])
        .output()
        .unwrap();
    assert!(
        env_port.status.success(),
        "{}",
        String::from_utf8_lossy(&env_port.stderr)
    );
    let flag_wins = bin()
        .env("CLAUDE_CONFIG_DIR", config.path())
        .env("MCP_OAUTH_CALLBACK_PORT", "49153")
        .current_dir(workspace.path())
        .args([
            "mcp",
            "add",
            "-s",
            "user",
            "-t",
            "http",
            "--callback-port",
            "49154",
            "flag-wins",
            "https://example.invalid/mcp",
        ])
        .output()
        .unwrap();
    assert!(
        flag_wins.status.success(),
        "{}",
        String::from_utf8_lossy(&flag_wins.stderr)
    );
    let invalid_env_port = bin()
        .env("CLAUDE_CONFIG_DIR", config.path())
        .env("MCP_OAUTH_CALLBACK_PORT", "0")
        .current_dir(workspace.path())
        .args([
            "mcp",
            "add",
            "-s",
            "user",
            "-t",
            "http",
            "bad-port",
            "https://example.invalid/mcp",
        ])
        .output()
        .unwrap();
    assert!(!invalid_env_port.status.success());
    let stdio_ignores_port = bin()
        .env("CLAUDE_CONFIG_DIR", config.path())
        .env("MCP_OAUTH_CALLBACK_PORT", "0")
        .current_dir(workspace.path())
        .args(["mcp", "add", "-s", "user", "stdio-ok", "fixture-command"])
        .output()
        .unwrap();
    assert!(
        stdio_ignores_port.status.success(),
        "{}",
        String::from_utf8_lossy(&stdio_ignores_port.stderr)
    );
    let saved: Value =
        serde_json::from_slice(&std::fs::read(config.path().join(".claude.json")).unwrap())
            .unwrap();
    assert_eq!(
        saved["mcpServers"]["env-port"]["oauth"]["callbackPort"],
        49153
    );
    assert_eq!(
        saved["mcpServers"]["flag-wins"]["oauth"]["callbackPort"],
        49154
    );
    assert!(saved["mcpServers"].get("bad-port").is_none());
}

#[test]
fn channels_and_development_channels_flags_are_hidden_from_help_and_validated() {
    let help = bin().arg("--help").output().unwrap();
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(!help_text.contains("--channels"));
    assert!(!help_text.contains("--dangerously-load-development-channels"));

    let bad_channel = bin()
        .args(["--channels", "invalid-entry", "-p", "hi"])
        .output()
        .unwrap();
    assert!(!bad_channel.status.success());
    assert!(
        String::from_utf8_lossy(&bad_channel.stderr)
            .contains("server:<name> or plugin:<name>@<marketplace>")
    );

    let bad_dev = bin()
        .args([
            "--dangerously-load-development-channels",
            "invalid-entry",
            "-p",
            "hi",
        ])
        .output()
        .unwrap();
    assert!(!bad_dev.status.success());
    assert!(
        String::from_utf8_lossy(&bad_dev.stderr)
            .contains("server:<name> or plugin:<name>@<marketplace>")
    );

    let workspace = noa_code_tools::tempdir().unwrap();
    let dev_ignored_in_print = bin()
        .current_dir(workspace.path())
        .args([
            "--dangerously-load-development-channels",
            "server:webhook",
            "-p",
            "--output-format",
            "json",
            "hello",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&dev_ignored_in_print.stderr);
    assert!(
        !stderr.contains("Type enable to continue"),
        "development channels must not prompt in -p mode: {stderr}"
    );
}

#[test]
fn plugin_seed_dir_registers_readonly_marketplaces_and_loads_cached_plugins() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let config = noa_code_tools::tempdir().unwrap();
    let seed1 = noa_code_tools::tempdir().unwrap();
    let seed2 = noa_code_tools::tempdir().unwrap();

    let write_seed = |seed: &std::path::Path, market: &str, plugin: &str, version: &str| {
        let mkt_dir = seed.join("marketplaces").join(market);
        std::fs::create_dir_all(mkt_dir.join(".claude-plugin")).unwrap();
        std::fs::write(
            mkt_dir.join(".claude-plugin/marketplace.json"),
            serde_json::json!({
                "name": market,
                "owner": {"name": "Seed Org"},
                "plugins": [{
                    "name": plugin,
                    "source": format!("./plugins/{plugin}"),
                    "description": format!("Seed {version}")
                }]
            })
            .to_string(),
        )
        .unwrap();
        let cache_dir = seed.join("cache").join(market).join(plugin).join(version);
        std::fs::create_dir_all(cache_dir.join(".claude-plugin")).unwrap();
        std::fs::write(
            cache_dir.join(".claude-plugin/plugin.json"),
            serde_json::json!({
                "name": plugin,
                "version": version,
                "description": format!("Cached {version}")
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            seed.join("known_marketplaces.json"),
            serde_json::json!({
                market: {
                    "source": {"source": "github", "repo": format!("seed-org/{market}")},
                    "installLocation": format!("/old-build-path/marketplaces/{market}"),
                    "autoUpdate": true
                }
            })
            .to_string(),
        )
        .unwrap();
    };

    write_seed(seed1.path(), "corp-market", "formatter", "1.2.0");
    write_seed(seed2.path(), "corp-market", "formatter", "9.9.9");
    write_seed(seed2.path(), "second-market", "linter", "2.0.0");

    let seed_env = std::env::join_paths([seed1.path(), seed2.path()]).unwrap();
    std::fs::create_dir_all(workspace.path().join(".claude")).unwrap();
    std::fs::write(
        workspace.path().join(".claude/settings.json"),
        r#"{"enabledPlugins":{"formatter@corp-market":true,"linter@second-market":true}}"#,
    )
    .unwrap();

    let list_markets = bin()
        .env("CLAUDE_CONFIG_DIR", config.path())
        .env("CLAUDE_CODE_PLUGIN_SEED_DIR", &seed_env)
        .current_dir(workspace.path())
        .args(["plugin", "marketplace", "list"])
        .output()
        .unwrap();
    assert!(
        list_markets.status.success(),
        "{}",
        String::from_utf8_lossy(&list_markets.stderr)
    );
    let mkt_stdout = String::from_utf8_lossy(&list_markets.stdout);
    assert!(mkt_stdout.contains("corp-market"), "{mkt_stdout}");
    assert!(mkt_stdout.contains("second-market"), "{mkt_stdout}");

    let update_fail = bin()
        .env("CLAUDE_CONFIG_DIR", config.path())
        .env("CLAUDE_CODE_PLUGIN_SEED_DIR", &seed_env)
        .current_dir(workspace.path())
        .args(["plugin", "marketplace", "update", "corp-market"])
        .output()
        .unwrap();
    assert!(!update_fail.status.success());
    let update_err = String::from_utf8_lossy(&update_fail.stderr);
    assert!(
        update_err.contains(
            &seed1
                .path()
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        ),
        "{update_err}"
    );

    let remove_fail = bin()
        .env("CLAUDE_CONFIG_DIR", config.path())
        .env("CLAUDE_CODE_PLUGIN_SEED_DIR", &seed_env)
        .current_dir(workspace.path())
        .args(["plugin", "marketplace", "remove", "corp-market"])
        .output()
        .unwrap();
    assert!(!remove_fail.status.success());
    let remove_err = String::from_utf8_lossy(&remove_fail.stderr);
    assert!(
        remove_err.contains(
            &seed1
                .path()
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        ),
        "{remove_err}"
    );

    let list_plugins = bin()
        .env("CLAUDE_CONFIG_DIR", config.path())
        .env("CLAUDE_CODE_PLUGIN_SEED_DIR", &seed_env)
        .current_dir(workspace.path())
        .args(["--trust-project-instructions", "plugin", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        list_plugins.status.success(),
        "{}",
        String::from_utf8_lossy(&list_plugins.stderr)
    );
    let plugins_json: Value = serde_json::from_slice(&list_plugins.stdout).unwrap();
    let entries = plugins_json.as_array().unwrap();
    let formatter = entries
        .iter()
        .find(|entry| entry["id"] == "formatter@corp-market")
        .expect("formatter loaded from first seed");
    assert_eq!(formatter["version"], "1.2.0");
    assert!(
        formatter["installPath"]
            .as_str()
            .unwrap()
            .contains("cache/corp-market/formatter/1.2.0"),
        "{formatter}"
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry["id"] == "linter@second-market")
    );
}
