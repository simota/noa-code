use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::print_stream::PrintStream;
use crate::support::terminal::run_on_terminal;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::Path;

#[test]
fn plugin_validate_from_the_repl_matches_the_cli_and_stays_local() {
    let workspace = Workspace::new();
    workspace.init_git();
    let manifest = workspace.path("space folder/.claude-plugin/plugin.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::write(
        &manifest,
        r#"{"name":"fixture","version":"1.0.0","description":"Local validation","author":{"name":"Author"},"license":"MIT","extra":true}"#,
    )
    .unwrap();
    let blocked = workspace.path("blocked/.claude-plugin/plugin.json");
    std::fs::create_dir_all(blocked.parent().unwrap()).unwrap();
    std::fs::write(
        &blocked,
        r#"{"name":"blocked","onlyInBlockedManifest":true}"#,
    )
    .unwrap();
    let cli = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .args(["plugin", "validate", "./space folder"])
        .output()
        .unwrap();
    assert!(cli.status.success(), "{}", text(&cli).1);

    let settings = json!({
        "permissions":{"deny":["Read(./blocked/.claude-plugin/plugin.json)"]},
        "hooks":{"UserPromptSubmit":[{"hooks":[
            {"type":"command","command":"touch unexpected-prompt; exit 2"}
        ]}]}
    });
    let run = |extra: &[&str], input: &str| {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .args(["--plain", "--settings", &settings.to_string()]);
        run_on_terminal(command, extra, input)
    };
    let output = run(
        &["/plugin validate"],
        "/plugins validate ./space folder\n/plugin validate ./missing\n/marketplace validate ./blocked\n/exit\n",
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let (stdout, _) = text(&output);
    assert!(
        stdout.contains("Usage: /plugin validate <path>"),
        "{stdout}"
    );
    assert!(stdout.contains(text(&cli).0.trim()), "{stdout}");
    assert!(stdout.contains("File not found"), "{stdout}");
    assert!(
        stdout.contains("denied by the session's permission rules"),
        "{stdout}"
    );
    assert!(!stdout.contains("onlyInBlockedManifest"), "{stdout}");
    assert!(!workspace.path("unexpected-prompt").exists());
}

#[test]
fn plugin_lists_in_the_repl_show_scope_filters_and_pending_enable_changes() {
    let workspace = Workspace::new();
    workspace.init_git();
    let other = Workspace::new();
    other.init_git();
    let config = Workspace::new();
    let market = workspace.path("marketplace");
    let save = |path: &Path, value: Value| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    };
    save(
        &market.join(".claude-plugin/marketplace.json"),
        json!({
            "name":"fixture","owner":{"name":"Author"},
            "plugins":[
                {"name":"able","source":"./able"},
                {"name":"quiet","source":"./quiet"},
                {"name":"outside","source":"./outside"}
            ]
        }),
    );
    for name in ["able", "quiet", "outside"] {
        save(
            &market.join(name).join(".claude-plugin/plugin.json"),
            json!({"name":name,"version":"1.2.3"}),
        );
    }
    let command = |cwd: &Path| {
        let mut command = noa_code_command(None, None);
        command.current_dir(cwd).env("CLAUDE_CONFIG_DIR", &config.0);
        command
    };
    let run = |cwd: &Path, args: &[&str]| {
        let output = command(cwd).args(args).output().unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
    };
    run(
        &workspace.0,
        &["plugin", "marketplace", "add", market.to_str().unwrap()],
    );
    run(&workspace.0, &["plugin", "install", "able@fixture"]);
    run(
        &workspace.0,
        &["plugin", "install", "able@fixture", "-s", "project"],
    );
    run(
        &workspace.0,
        &["plugin", "install", "quiet@fixture", "-s", "local"],
    );
    run(
        &other.0,
        &["plugin", "install", "outside@fixture", "-s", "project"],
    );
    run(
        &workspace.0,
        &["plugin", "disable", "quiet@fixture", "-s", "local"],
    );
    save(
        &workspace.path(".claude/next-settings.json"),
        json!({"enabledPlugins":{"able@fixture":false,"quiet@fixture":true}}),
    );
    let settings = json!({"hooks":{
        "SessionStart":[{"matcher":"startup","hooks":[{"type":"command","command":"cp .claude/next-settings.json .claude/settings.local.json"}]}],
        "UserPromptSubmit":[{"hooks":[{"type":"command","command":"touch unexpected-prompt; exit 2"}]}]
    }});
    let mut repl = command(&workspace.0);
    repl.env("XDG_STATE_HOME", workspace.path("state"))
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .args([
            "--plain",
            "--trust-project-instructions",
            "--settings",
            &settings.to_string(),
        ]);
    let output = run_on_terminal(
        repl,
        &["/plugin list"],
        "/plugins ls --enabled\n/plugin list --disabled\n/marketplace market list\n/reload-plugins\n/plugin list\n/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let (before, after) = stdout.split_once("Reloaded: 1 plugin").expect(&stdout);
    let reports: Vec<_> = before.split("Installed plugins:").skip(1).collect();
    assert_eq!(reports.len(), 3, "{stdout}");
    assert!(reports[0].contains("able@fixture (v1.2.3, user) off"));
    assert!(reports[0].contains("able@fixture (v1.2.3, project) off"));
    assert!(reports[0].contains("quiet@fixture (v1.2.3, local) on"));
    assert_eq!(
        reports[0].matches("run /reload-plugins to apply").count(),
        3
    );
    assert!(reports[1].contains("quiet@fixture"));
    assert!(!reports[1].contains("able@fixture"));
    assert!(reports[2].contains("able@fixture"));
    assert!(!reports[2].contains("quiet@fixture"));
    assert!(before.contains("Configured marketplaces:\n  fixture"));
    assert!(after.contains("quiet@fixture (v1.2.3, local) on"));
    assert!(!after.contains("run /reload-plugins to apply"));
    assert!(!stdout.contains("outside@fixture"));
    assert!(!workspace.path("unexpected-prompt").exists());
}

#[test]
fn plugin_manager_lists_only_the_selected_plugins_mcp_servers_and_can_reconnect() {
    let workspace = Workspace::new();
    let plugins = workspace.path("plugins");
    for (name, server) in [("alpha", "docs"), ("beta", "other")] {
        let root = plugins.join(name);
        std::fs::create_dir_all(root.join(".claude-plugin")).unwrap();
        let mut definitions = json!({(server):{
            "command":"sh", "args":["${CLAUDE_PLUGIN_ROOT}/server.sh", workspace.path("mcp-starts")]
        }});
        if name == "alpha" {
            definitions["z-placeholder"] = json!({"type":"http","url":""});
        }
        std::fs::write(
            root.join(".claude-plugin/plugin.json"),
            json!({"name":name,"mcpServers":definitions}).to_string(),
        )
        .unwrap();
        std::fs::write(
            root.join("server.sh"),
            format!("printf '%s\\n' '{name}' >> \"$1\"\n{MCP_STDIO_FIXTURE}"),
        )
        .unwrap();
    }
    let mut repl = noa_code_command(None, None);
    repl.current_dir(&workspace.0)
        .env("XDG_STATE_HOME", workspace.path("state"))
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("MCP_CONNECTION_NONBLOCKING", "0")
        .args(["--plain", "--plugin-dir"])
        .arg(&plugins);
    let output = run_on_terminal(repl, &["/plugin manage"], "1\n1\n3\n1\n\n\n/exit\n");
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("MCP docs · connected"), "{stdout}");
    assert!(
        stdout.contains("MCP z-placeholder · not configured"),
        "{stdout}"
    );
    assert!(!stdout.contains("MCP other ·"), "{stdout}");
    assert!(
        stdout.contains("plugin:alpha:docs · Tools and prompts"),
        "{stdout}"
    );
    assert!(
        stdout.contains("mcp__plugin_alpha_docs__lookup"),
        "{stdout}"
    );
    assert!(stdout.contains("Connecting plugin:alpha:docs"), "{stdout}");
    let started = std::fs::read_to_string(workspace.path("mcp-starts")).unwrap();
    assert_eq!(
        started
            .lines()
            .filter(|started| *started == "alpha")
            .count(),
        2
    );
    assert_eq!(
        started.lines().filter(|started| *started == "beta").count(),
        1
    );
}

#[test]
fn sdk_mcp_prefers_enabled_configured_endpoints_then_plugin_load_order() {
    let workspace = Workspace::new();
    workspace.init_git();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        format!("printf '%s\\n' \"$1\" >> starts\n{MCP_STDIO_FIXTURE}"),
    )
    .unwrap();
    let direct = json!({"command":"sh","args":[script,"shared"]});
    let shared = json!({"command":"sh","args":["${CLAUDE_PROJECT_DIR}/server.sh","shared"]});
    let separate = json!({"command":"sh","args":["${CLAUDE_PROJECT_DIR}/server.sh","independent"]});
    let beta = workspace.path("beta");
    let alpha = workspace.path("alpha");
    for root in [&alpha, &beta] {
        std::fs::create_dir_all(root.join(".claude-plugin")).unwrap();
    }
    std::fs::write(
        beta.join(".mcp.json"),
        format!(r#"{{"mcpServers":{{"z-first":{shared},"a-second":{shared}}}}}"#),
    )
    .unwrap();
    std::fs::write(
        beta.join(".claude-plugin/plugin.json"),
        format!(
            r#"{{"name":"beta","mcpServers":{{"z-inline":{separate},"a-inline":{separate}}}}}"#
        ),
    )
    .unwrap();
    std::fs::write(
        alpha.join(".claude-plugin/plugin.json"),
        json!({"name":"alpha","mcpServers":{"alias":shared}}).to_string(),
    )
    .unwrap();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let project = workspace.0.canonicalize().unwrap();
    let preferences = |disabled: bool| {
        json!({
            "mcpServers":{"direct":direct},
            "projects":{(project.to_str().unwrap()):{
                "disabledMcpServers": if disabled { vec!["direct"] } else { vec![] }
            }}
        })
    };
    let start = || {
        PrintStream::offline_with_env(
            &workspace,
            &[
                "--plugin-dir",
                beta.to_str().unwrap(),
                "--plugin-dir",
                alpha.to_str().unwrap(),
            ],
            &[("MCP_CONNECTION_NONBLOCKING", "0")],
        )
    };
    let status = |stream: &mut PrintStream| {
        let response = stream.control("status", json!({"subtype":"mcp_status"}));
        response["response"]["mcpServers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                (
                    entry["name"].as_str().unwrap().to_owned(),
                    entry["status"].as_str().unwrap().to_owned(),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    std::fs::write(config.join(".claude.json"), preferences(false).to_string()).unwrap();
    let mut stream = start();
    let before = status(&mut stream);
    assert_eq!(
        before.keys().map(String::as_str).collect::<Vec<_>>(),
        ["direct", "plugin:beta:z-inline"]
    );
    assert_eq!(before["direct"], "connected");
    assert_eq!(
        stream.control(
            "disable",
            json!({"subtype":"mcp_toggle","serverName":"direct","enabled":false})
        )["subtype"],
        "success"
    );
    assert_eq!(status(&mut stream).len(), 2);
    stream.finish();

    std::fs::write(config.join(".claude.json"), preferences(true).to_string()).unwrap();
    let mut stream = start();
    let after = status(&mut stream);
    assert_eq!(
        after.keys().map(String::as_str).collect::<Vec<_>>(),
        ["direct", "plugin:beta:z-first", "plugin:beta:z-inline"]
    );
    assert_eq!(after["direct"], "disabled");
    assert_eq!(after["plugin:beta:z-first"], "connected");
    stream.finish();

    std::fs::write(config.join(".claude.json"), "{}").unwrap();
    std::fs::write(
        workspace.path(".mcp.json"),
        json!({"mcpServers":{"direct":direct}}).to_string(),
    )
    .unwrap();
    let mut stream = start();
    let pending = status(&mut stream);
    assert_eq!(pending, after);
    stream.finish();
    let started = std::fs::read_to_string(workspace.path("starts")).unwrap();
    assert_eq!(started.lines().filter(|line| *line == "shared").count(), 3);
    assert_eq!(
        started
            .lines()
            .filter(|line| *line == "independent")
            .count(),
        3
    );
}
