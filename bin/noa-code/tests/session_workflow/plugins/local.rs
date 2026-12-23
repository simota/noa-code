use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::terminal::run_on_terminal;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;
use std::process::Stdio;

#[test]
fn local_plugin_skills_and_commands_reach_prompt_hooks_under_the_plugin_name() {
    let workspace = Workspace::new();
    let plugin = workspace.path("local-plugin");
    for path in [".claude-plugin", "skills/check", "extras"] {
        std::fs::create_dir_all(plugin.join(path)).unwrap();
    }
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"samples","commands":"./extras"}"#,
    )
    .unwrap();
    std::fs::write(plugin.join("skills/check/SKILL.md"), "Check examples.").unwrap();
    std::fs::write(plugin.join("extras/status.md"), "Summarize status.").unwrap();
    let mapped = workspace.path("mapped-plugin");
    std::fs::create_dir_all(mapped.join(".claude-plugin")).unwrap();
    std::fs::write(
        mapped.join(".claude-plugin/plugin.json"),
        r#"{"name":"mapped","commands":{"about":{"content":"Summarize $ARGUMENTS."},"status":{"source":"./details.md"}}}"#,
    )
    .unwrap();
    std::fs::write(mapped.join("details.md"), "Summarize $ARGUMENTS.").unwrap();
    let settings = json!({"hooks":{"UserPromptExpansion":[{"matcher":"^(samples|mapped):","hooks":[{
        "type":"command","command":"cat > expansion.json; printf 'plugin invocation blocked' >&2; exit 2"
    }]}]}}).to_string();
    for command in [
        "samples:check",
        "samples:status",
        "mapped:about",
        "mapped:status",
    ] {
        let prompt = format!("/{command} example argument");
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("XDG_STATE_HOME", &workspace.0)
            .args([
                "-p",
                "--output-format",
                "json",
                "--no-session-persistence",
                "--plugin-dir",
            ])
            .arg(&plugin)
            .arg("--plugin-dir")
            .arg(&mapped)
            .args(["--settings", &settings, &prompt])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["num_turns"], 0);
        let input: Value =
            serde_json::from_slice(&std::fs::read(workspace.path("expansion.json")).unwrap())
                .unwrap();
        assert_eq!(input["command_name"], command);
        assert_eq!(input["command_source"], "plugin");
        assert_eq!(input["command_args"], "example argument");
    }
}

#[test]
fn local_plugin_folder_selects_an_agent_by_scoped_name_and_by_unique_short_name() {
    let workspace = Workspace::new();
    let parent = workspace.path("plugins");
    let plugin = parent.join("local");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(plugin.join("agents/review")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"samples"}"#,
    )
    .unwrap();
    std::fs::write(
        plugin.join("agents/review/audit.md"),
        "---\nname: audit\ndescription: Audit examples.\n---\nAudit the examples.",
    )
    .unwrap();
    for (agent, use_env) in [("audit", false), ("samples:review:audit", true)] {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &workspace.0)
            .env("XDG_CONFIG_HOME", &workspace.0)
            .args([
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--agent",
                agent,
            ]);
        if use_env {
            command.env("CLAUDE_CODE_PLUGIN_DIRS", &parent);
        } else {
            command.arg("--plugin-dir").arg(&parent);
        }
        let output = command
            .arg("/context all")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let (stdout, _) = text(&output);
        let init: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
        assert_eq!(init["agent"], "samples:review:audit");
        assert!(
            init["agents"]
                .as_array()
                .unwrap()
                .contains(&json!("samples:review:audit"))
        );
    }
}

#[test]
fn local_plugin_configuration_saves_public_options_and_reloads_mcp_without_reexpanding_them() {
    let workspace = Workspace::new();
    workspace.init_git();
    let plugin = workspace.path("profile");
    let config = workspace.path("config");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(workspace.path(".claude")).unwrap();
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({"pluginConfigs":{"profile@inline":{
            "options":{"privateValue":"fixture-private-value"},
            "mcpServers":{"other":{"option":"preserve"}}
        }}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        r#"{"pluginConfigs":{"profile@inline":{"options":{"target":"project override"}}}}"#,
    )
    .unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        json!({
            "name":"profile",
            "userConfig":{
                "privateValue":{"type":"string","title":"Private option","description":"Fixture","sensitive":true},
                "tags":{"type":"string","title":"Tags","description":"Fixture","multiple":true,"default":["test"]},
                "target":{"type":"string","title":"Target","description":"Server argument","default":"initial"}
            },
            "mcpServers":{
                "configured":{"command":"sh","args":["${CLAUDE_PLUGIN_ROOT}/stdio.sh","${user_config.target}"]},
                "private":{"command":"sh","args":["${CLAUDE_PLUGIN_ROOT}/stdio.sh","${user_config.privateValue}"]}
            }
        }).to_string()
    ).unwrap();
    std::fs::write(
        plugin.join("stdio.sh"),
        format!(
            "printf '%s\\n' \"$1\" >> \"$CLAUDE_PROJECT_DIR/option-values\"\n{MCP_STDIO_FIXTURE}"
        ),
    )
    .unwrap();
    let command = || {
        let mut repl = noa_code_command(None, None);
        repl.current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("MCP_CONNECTION_NONBLOCKING", "0")
            .env("NOA_OPTION_TOKEN", "expanded-if-read-twice")
            .args(["--plain", "--plugin-dir"])
            .arg(&plugin);
        repl
    };
    let output = run_on_terminal(
        command(),
        &[],
        "/plugin manage\n1\n1\n2\nliteral ${NOA_OPTION_TOKEN}\n3\n\n/config\n1\nchanged through settings\n/mcp\n/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Configure options"), "{stdout}\n{stderr}");
    assert_eq!(stdout.matches("Reloaded:").count(), 2, "{stdout}\n{stderr}");
    assert!(
        stdout.contains("plugin:profile:configured  connected"),
        "{stdout}\n{stderr}"
    );
    assert!(!stdout.contains("Private option"), "{stdout}\n{stderr}");
    assert!(!stdout.contains("fixture-private-value") && !stderr.contains("fixture-private-value"));
    let (_, config_rows) = stdout.split_once("Plugin settings").unwrap();
    assert!(config_rows.contains("profile@inline · Target"));
    assert!(!config_rows.contains("Tags"));
    assert_eq!(
        std::fs::read_to_string(workspace.path("option-values")).unwrap(),
        "initial\nliteral ${NOA_OPTION_TOKEN}\nchanged through settings\n",
    );
    let saved: Value =
        serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert_eq!(
        saved["pluginConfigs"]["profile@inline"]["options"]["target"],
        "changed through settings"
    );
    assert_eq!(
        saved["pluginConfigs"]["profile@inline"]["mcpServers"]["other"]["option"],
        "preserve"
    );

    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let transcript = workspace.path("existing.jsonl");
    Session::save(
        &transcript,
        SessionConfig {
            cwd: workspace.0.clone(),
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
                blocks: vec![Block::Text("Earlier request".into())],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("Earlier answer".into())],
            },
        ],
        Some(&StopReason::EndTurn),
    )
    .unwrap();
    let mut resumed = command();
    resumed.arg("--resume").arg(&transcript);
    let output = run_on_terminal(
        resumed,
        &[],
        "/config\n1\nresumed setting\n/reload-plugins --force\n/mcp\n/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Run /reload-plugins --force to apply."),
        "{stdout}\n{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("option-values")).unwrap(),
        "initial\nliteral ${NOA_OPTION_TOKEN}\nchanged through settings\nchanged through settings\nresumed setting\n"
    );
}

#[test]
fn plugin_install_and_enable_prompt_for_options_once_values_are_missing() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = workspace.path("config");
    let market = workspace.path("market");
    std::fs::create_dir_all(market.join(".claude-plugin")).unwrap();
    std::fs::write(
        market.join(".claude-plugin/marketplace.json"),
        r#"{"name":"team","plugins":[{"name":"first","source":"./first"},{"name":"second","source":"./second"},{"name":"third","source":"./third"}]}"#,
    ).unwrap();
    for name in ["first", "second", "third"] {
        let definition = market.join(name).join(".claude-plugin");
        std::fs::create_dir_all(&definition).unwrap();
        std::fs::write(definition.join("plugin.json"), json!({
            "name":name,
            "userConfig":{"mode":{"type":"string","title":"Mode","description":"Choose runtime mode",
                "options":["observe","respond"],"required":true}},
        }).to_string()).unwrap();
    }
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9");
        command
    };
    for args in [
        vec!["plugin", "marketplace", "add", market.to_str().unwrap()],
        vec!["plugin", "install", "first@team"],
        vec!["plugin", "disable", "first@team"],
    ] {
        let output = command().args(&args).output().unwrap();
        assert!(output.status.success(), "{args:?} {:?}", text(&output));
    }
    let mut repl = command();
    repl.arg("--plain");
    let output = run_on_terminal(
        repl,
        &[],
        "/plugin enable first@team\n1\n2\n2\n/plugin install second@team\n1\n1\n1\n2\n/plugin disable first@team\n/config\n\n/plugin enable first@team\n/plugin install third@team\n1\n3\n/plugin list\n/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert_eq!(
        stdout.matches("Mode · Choose runtime mode").count(),
        2,
        "{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("first@team (vunknown, user) on"),
        "{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("second@team (vunknown, user) on"),
        "{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("1. second@team · Mode"),
        "{stdout}\n{stderr}"
    );
    assert!(
        !stdout.contains("first@team · Mode  "),
        "{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("You can finish configuring third@team from /plugin manage."),
        "{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("third@team (vunknown, user) on"),
        "{stdout}\n{stderr}"
    );
    let saved: Value =
        serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert_eq!(
        saved["pluginConfigs"]["first@team"]["options"]["mode"],
        "respond"
    );
    assert_eq!(
        saved["pluginConfigs"]["second@team"]["options"]["mode"],
        "observe"
    );
    assert!(saved["pluginConfigs"]["third@team"].is_null());
}

#[test]
fn local_plugin_registers_stdio_mcp_from_default_and_inline_sources() {
    let workspace = Workspace::new();
    let plugin = workspace.path("plugin with spaces");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    let config = json!({"name":"extras","mcpServers":{"docs":{
        "command":"sh","args":["${CLAUDE_PLUGIN_ROOT}/stdio.sh", "${CLAUDE_PROJECT_DIR}"]
    }}});
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        config.to_string(),
    )
    .unwrap();
    std::fs::write(plugin.join(".mcp.json"), r#"{"mcpServers":{
        "docs":{"command":"/nonexistent-fixture"},
        "versions":{"command":"sh","args":["${CLAUDE_PLUGIN_ROOT}/stdio.sh","${CLAUDE_PROJECT_DIR}","versions"]}
    }}"#).unwrap();
    std::fs::write(plugin.join("stdio.sh"), format!(
        "test \"$1\" = \"$CLAUDE_PROJECT_DIR\" && test \"$0\" = \"$CLAUDE_PLUGIN_ROOT/stdio.sh\" || exit 1\n{MCP_STDIO_FIXTURE}"
    )).unwrap();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--plugin-dir",
            plugin.to_str().unwrap(),
            "/mcp",
        ],
        "",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    for (label, tool) in [
        ("plugin:extras:docs", "mcp__plugin_extras_docs__lookup"),
        (
            "plugin:extras:versions",
            "mcp__plugin_extras_versions__lookup",
        ),
    ] {
        assert!(stdout.contains(&format!("{label}  connected")), "{stdout}");
        assert!(stdout.contains(tool), "{stdout}");
    }
    let strict = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--plugin-dir",
            plugin.to_str().unwrap(),
            "--strict-mcp-config",
            "/mcp",
        ],
        "",
    );
    assert!(strict.status.success(), "{:?}", text(&strict));
    assert!(text(&strict).0.contains("No MCP servers configured."));
    let policy = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--plugin-dir",
            plugin.to_str().unwrap(),
            "--settings",
            r#"{"deniedMcpServers":[{"serverName":"plugin:extras:docs"}]}"#,
            "/mcp",
        ],
        "",
    );
    assert!(policy.status.success(), "{:?}", text(&policy));
    let (stdout, _) = text(&policy);
    assert!(!stdout.contains("plugin:extras:docs"), "{stdout}");
    assert!(
        stdout.contains("plugin:extras:versions  connected"),
        "{stdout}"
    );
    let frame = json!({"type":"control_request","request_id":"call","request":{
        "subtype":"mcp_call","tool":"mcp__plugin_extras_docs__lookup","arguments":{}
    }});
    let mut process = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("XDG_CONFIG_HOME", &workspace.0)
        .env("MCP_CONNECTION_NONBLOCKING", "0")
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--plugin-dir",
            plugin.to_str().unwrap(),
            "--allowedTools=mcp__plugin_extras_docs__lookup",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(process.stdin.take().unwrap(), "{frame}").unwrap();
    let output = process.wait_with_output().unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        reply["response"]["response"]["content"][0]["text"],
        "fixture lookup result"
    );
}
