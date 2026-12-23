use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::run_on_terminal;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn plugin_install_preview_reads_local_components_and_remote_declarations_without_installing() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let marketplace = workspace.path("market");
    let write = |path: &str, contents: &str| {
        let file = marketplace.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, contents).unwrap();
    };
    write(
        ".claude-plugin/marketplace.json",
        &json!({"name":"preview","owner":{"name":"Fixture"},"metadata":{"pluginRoot":"./"},"plugins":[
            {"name":"local","source":"local"},
            {"name":"remote","source":{"source":"github","repo":"fixtures/remote"},
             "commands":{"catalog-command":{"content":"PRIVATE COMMAND BODY"}},
             "skills":["./first","./second"],
             "mcpServers":{"catalog-api":{"command":"PRIVATE SERVER COMMAND"}}},
            {"name":"bare-remote","source":{"source":"github","repo":"fixtures/bare"}}
        ]})
        .to_string(),
    );
    write(
        "local/.claude-plugin/plugin.json",
        r#"{"name":"local","description":"Local preview fixture.","commands":{
            "file-command":{"source":"./command.md"},
            "inline-command":{"content":"An inline command body with a useful description."}
        }}"#,
    );
    let prompt = "---\ndescription: Review the sample application and its configuration thoroughly.\n---\nInspect the configuration and explain each enabled setting.\n";
    write("local/command.md", prompt);
    write("local/skills/check/SKILL.md", prompt);
    write("local/agents/reviewer.md", prompt);
    write(
        "local/hooks/hooks.json",
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch unexpected-preview"}]}]}}"#,
    );
    write(
        "local/.mcp.json",
        r#"{"mcpServers":{"probe":{"command":"touch","args":["unexpected-preview"]}}}"#,
    );
    write(
        "local/.lsp.json",
        r#"{"rust":{"command":"touch","args":["unexpected-preview"],"extensionToLanguage":{".rs":"rust"}}}"#,
    );
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("GIT_ALLOW_PROTOCOL", "file");
        command
    };
    let registration = command()
        .args(["plugin", "marketplace", "add"])
        .arg(&marketplace)
        .output()
        .unwrap();
    assert!(registration.status.success(), "{:?}", text(&registration));
    let mut repl = command();
    repl.env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .args(["--plain", "--trust-project-instructions"]);
    let output = run_on_terminal(
        repl,
        &["/plugin install local@preview"],
        "\n/plugin install remote@preview\n\n/plugin install bare-remote@preview\n\n/plugin list\n/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    for expected in [
        "Local preview fixture.",
        "Will install",
        "Skills and commands (3)  check, file-command, inline-command",
        "Agents (1)  reviewer",
        "Hooks (1)  SessionStart",
        "MCP servers (1)  probe",
        "LSP servers (1)  rust",
        "Projected token cost",
        "Declared by the marketplace",
        "Commands · catalog-command",
        "Skills · 2 file or directory references",
        "MCP servers · catalog-api",
        "Component summary unavailable before installation.",
        "No plugins installed.",
    ] {
        assert!(stdout.contains(expected), "missing {expected:?}\n{stdout}");
    }
    assert_eq!(stdout.matches("Will install").count(), 1, "{stdout}");
    assert_eq!(
        stdout.matches("Projected token cost").count(),
        1,
        "{stdout}"
    );
    assert!(!stdout.contains("PRIVATE COMMAND BODY"));
    assert!(!stdout.contains("PRIVATE SERVER COMMAND"));
    assert!(!workspace.path("unexpected-preview").exists());
    assert!(!marketplace.join("local/unexpected-preview").exists());
    assert!(!config.path("plugins/installed_plugins.json").exists());
}

#[test]
fn plugin_details_reads_component_inventory_and_estimates_cost_without_running_tools() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let plugin = workspace.path("fixture");
    let write = |file: &str, contents: &str| {
        let file = plugin.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, contents).unwrap();
    };
    write(
        ".claude-plugin/plugin.json",
        r#"{"name":"fixture","version":"1.2.3","description":"A fixture plugin."}"#,
    );
    let document = format!(
        "---\ndescription: {}\n---\n{}\n",
        "d".repeat(80),
        "b".repeat(120)
    );
    write("skills/review/SKILL.md", &document);
    write("agents/reviewer.md", &document);
    write("commands/format.md", &document);
    write(
        "hooks/hooks.json",
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch unexpected"}]}]}}"#,
    );
    write(
        ".mcp.json",
        r#"{"mcpServers":{"probe":{"command":"touch","args":["unexpected"]}}}"#,
    );
    write(
        ".lsp.json",
        r#"{"rust":{"command":"touch","args":["unexpected"],"extensionToLanguage":{".rs":"rust"}}}"#,
    );
    for name in ["fixture", "fixture@inline"] {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .args([
                "--plugin-dir",
                plugin.to_str().unwrap(),
                "plugin",
                "details",
                name,
            ])
            .output()
            .unwrap();
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(stdout.starts_with(
            "fixture 1.2.3\n  Description: A fixture plugin.\n  Source: fixture@inline\n"
        ));
        for row in [
            "Skills (2)  format, review",
            "Agents (1)  reviewer",
            "Hooks (1)  SessionStart",
            "MCP servers (1)  probe",
            "LSP servers (1)  rust",
            "Always-on:   ~70 tok",
            "Per-component (rounded)",
        ] {
            assert!(stdout.contains(row), "{stdout}");
        }
        assert!(
            stdout
                .lines()
                .filter(|line| line.matches("~30").count() == 1)
                .count()
                >= 3,
            "{stdout}"
        );
    }
    assert!(!workspace.path("unexpected").exists());
    assert!(!plugin.join("unexpected").exists());
}
