use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_RESOURCE_FIXTURE;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn sdk_safe_mode_refuses_live_mcp_and_does_not_register_callbacks() {
    let workspace = Workspace::new();
    let mut stream = PrintStream::offline(&workspace, &["--safe-mode"]);
    let response = stream.control(
        "init",
        json!({
            "subtype":"initialize",
            "sdkMcpServers":["fixture"],
            "hooks":{"SessionStart":[{"hookCallbackIds":["fixture-hook"]}]}
        }),
    );
    assert_eq!(response["subtype"], "success");
    assert!(response["response"].get("hooks_applied").is_none());
    let response = stream.control(
        "set",
        json!({
            "subtype":"mcp_set_servers",
            "servers":{"fixture":{"type":"sdk"}}
        }),
    );
    assert_eq!(response["subtype"], "error");
    assert_eq!(response["error"], "MCP servers are disabled in safe mode");
    stream.send(json!({"type":"user","message":{"role":"user","content":"/context all"}}));
    assert_eq!(stream.until("result")["local_command"], "context");
    stream.finish();
}

#[test]
fn safe_mode_suppresses_launch_customizations_and_preserves_permissions_and_builtin_tools() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(workspace.path("CLAUDE.md"), "Fixture guide.").unwrap();
    std::fs::write(config.join("settings.json"), r#"{"permissions":{"deny":["Bash"]},"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch user-hook"}]}]}}"#).unwrap();
    let settings = r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch explicit-hook"}]}]}}"#;
    let mcp = r#"{"mcpServers":{"fixture":{"command":"sh","args":["-c","touch explicit-mcp"]}}}"#;
    let run = |flags: &[&str], value: &str| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_SAFE_MODE", value)
            .env("XDG_STATE_HOME", &workspace.0)
            .args(flags)
            .args([
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--trust-project-instructions",
                "--settings",
                settings,
                "--mcp-config",
                mcp,
                "--agents",
                r#"{"custom-fixture":{"description":"Custom fixture","prompt":"Fixture."}}"#,
                "/context all",
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    for result in [run(&["--safe-mode"], "0"), run(&[], "1")] {
        let (stdout, stderr) = text(&result);
        assert!(result.status.success(), "{stdout}\n{stderr}");
        let init = stdout
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|event| event["subtype"] == "init")
            .unwrap();
        assert_eq!(init["mcp_servers"], json!([]));
        let tools = init["tools"].as_array().unwrap();
        assert!(tools.contains(&json!("Read")), "{tools:?}");
        assert!(tools.contains(&json!("Write")), "{tools:?}");
        assert!(!tools.contains(&json!("Bash")), "{tools:?}");
        assert!(!stdout.contains("custom-fixture"));
        assert!(!stdout.contains("CLAUDE.md"));
    }
    assert!(!workspace.path("user-hook").exists());
    assert!(!workspace.path("explicit-hook").exists());
    assert!(!workspace.path("explicit-mcp").exists());
}

#[test]
fn restricted_mode_keeps_explicit_settings_and_mcp_but_ignores_workspace_customizations() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    std::fs::write(workspace.path("CLAUDE.md"), "Workspace guide.").unwrap();
    std::fs::write(
        config.join("settings.json"),
        r#"{"permissions":{"deny":["Read"]},"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch user-hook"}]}]}}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        r#"{"permissions":{"deny":["Grep"]}}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.path(".mcp.json"),
        r#"{"mcpServers":{"ambient":{"command":"sh","args":["-c","touch ambient-mcp"]}}}"#,
    )
    .unwrap();
    let script = workspace.path("restricted-server.sh");
    std::fs::write(&script, MCP_RESOURCE_FIXTURE).unwrap();
    let mcp = json!({"mcpServers":{"explicit":{"command":"sh","args":[script]}}}).to_string();
    let settings = r#"{"permissions":{"deny":["NotebookEdit"]},"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch explicit-hook"}]}]}}"#;
    let run = |flags: &[&str], env: &str| {
        let result = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CODE_RESTRICTED", env)
            .args([
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--trust-project-instructions",
                "--settings",
                settings,
                "--mcp-config",
                &mcp,
            ])
            .args(flags)
            .args(["--", "/context all"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let (stdout, stderr) = text(&result);
        assert!(result.status.success(), "{stdout}\n{stderr}");
        assert!(!stdout.contains("CLAUDE.md"), "{stdout}");
        let init = stdout
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|event| event["subtype"] == "init")
            .unwrap();
        assert_eq!(init["mcp_servers"][0]["name"], "explicit");
        assert_eq!(init["mcp_servers"][0]["status"], "connected");
        assert_eq!(init["mcp_servers"].as_array().unwrap().len(), 1);
        init["tools"].as_array().unwrap().clone()
    };
    for tools in [
        run(&["--restricted"], "0"),
        run(&["--tools", "default"], "1"),
    ] {
        for tool in ["Read", "Write", "Edit", "Grep", "WebSearch"] {
            assert!(tools.contains(&json!(tool)), "{tools:?}");
        }
        for tool in ["NotebookEdit", "Bash", "Monitor", "WebFetch", "CronCreate"] {
            assert!(!tools.contains(&json!(tool)), "{tools:?}");
        }
    }
    let tools = run(
        &["--restricted", "--tools", "Read,Bash,WebFetch,CronCreate"],
        "0",
    );
    for tool in ["Read", "Bash", "WebFetch", "CronCreate"] {
        assert!(tools.contains(&json!(tool)), "{tools:?}");
    }
    assert!(workspace.path("explicit-hook").exists());
    assert!(!workspace.path("user-hook").exists());
    assert!(!workspace.path("ambient-mcp").exists());
}

#[test]
fn restricted_mode_rejects_bypass_at_launch_and_during_sdk_permission_changes() {
    let workspace = Workspace::new();
    for arguments in [
        &["--permission-mode", "bypassPermissions"][..],
        &["--dangerously-skip-permissions"],
        &["--allow-dangerously-skip-permissions"],
        &["--permissions", "full"],
        &[
            "--settings",
            r#"{"permissions":{"defaultMode":"bypassPermissions"}}"#,
        ],
    ] {
        let result = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .args(["-p", "--restricted", "/context all"])
            .args(arguments)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let (_, stderr) = text(&result);
        assert!(!result.status.success(), "{arguments:?}");
        assert!(
            stderr.contains("bypassPermissions not supported in restricted mode"),
            "{stderr}"
        );
    }
    let mut stream = PrintStream::offline(&workspace, &["--restricted"]);
    let response = stream.control(
        "blocked",
        json!({"subtype":"set_permission_mode","mode":"bypassPermissions"}),
    );
    assert_eq!(response["subtype"], "error");
    assert!(
        response
            .to_string()
            .contains("bypassPermissions not supported in restricted mode")
    );
    let response = stream.control(
        "allowed",
        json!({"subtype":"set_permission_mode","mode":"acceptEdits"}),
    );
    assert_eq!(response["subtype"], "success");
    stream.finish();
}

#[test]
fn bare_mode_uses_explicit_mcp_and_keeps_only_its_builtin_tools() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_RESOURCE_FIXTURE).unwrap();
    std::fs::write(workspace.path("CLAUDE.md"), "Implicit guide.").unwrap();
    std::fs::write(
        workspace.path(".mcp.json"),
        json!({"mcpServers":{
            "discovered":{"command":"sh","args":[&script]}
        }})
        .to_string(),
    )
    .unwrap();
    let config = json!({"mcpServers":{"explicit":{"command":"sh","args":[script]}}}).to_string();
    let settings = json!({"hooks":{"SessionStart":[{"hooks":[
        {"type":"command","command":"touch hook-ran"}
    ]}]}})
    .to_string();
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "--bare",
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--trust-project-instructions",
            "--mcp-config",
            &config,
            "--settings",
            &settings,
            "/context all",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let events = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let init = events
        .iter()
        .find(|event| event["subtype"] == "init")
        .unwrap();
    let tools = init["tools"].as_array().unwrap();
    for name in ["Bash", "Edit", "Read"] {
        assert!(tools.contains(&json!(name)), "{tools:?}");
    }
    for name in [
        "Write",
        "Agent",
        "WebFetch",
        "Skill",
        "Monitor",
        "TaskCreate",
    ] {
        assert!(!tools.contains(&json!(name)), "{tools:?}");
    }
    assert_eq!(init["mcp_servers"][0]["name"], "explicit");
    assert_eq!(init["mcp_servers"].as_array().unwrap().len(), 1);
    assert!(!stdout.contains("CLAUDE.md"));
    assert!(!workspace.path("hook-ran").exists());
}

#[test]
fn bare_mode_exposes_added_directory_skills_but_not_its_commands() {
    let workspace = Workspace::new();
    let addon = workspace.path("extra");
    let native = addon.join(".claude/skills/addon");
    let commands = addon.join(".claude/commands");
    std::fs::create_dir_all(&native).unwrap();
    std::fs::create_dir_all(&commands).unwrap();
    std::fs::write(
        native.join("SKILL.md"),
        "---\nname: addon\ndescription: Additional skill\n---\nExplicit skill body.",
    )
    .unwrap();
    std::fs::write(
        commands.join("extra-command.md"),
        "Additional command body.",
    )
    .unwrap();
    let run = |name, prompt| {
        let session = workspace.path(name);
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
            .env("XDG_STATE_HOME", &workspace.0)
            .args(["--bare", "-p", "--session"])
            .arg(&session)
            .arg("--add-dir")
            .arg(&addon)
            .arg("--")
            .arg(prompt)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            text(&output).1.contains("cannot build request"),
            "{:?}",
            text(&output)
        );
        std::fs::read_to_string(session).unwrap()
    };
    assert!(run("skill.jsonl", "/addon").contains("Explicit skill body."));
    assert!(!run("command.jsonl", "/extra-command").contains("Additional command body."));
}

#[test]
fn bare_mode_does_not_register_sdk_hooks() {
    let workspace = Workspace::new();
    let mut stream = PrintStream::offline(&workspace, &["--bare"]);
    let initialized = stream.control(
        "initialize",
        json!({
            "subtype":"initialize",
            "hooks":{"SessionStart":[{"hookCallbackIds":["startup"]}]}
        }),
    );
    assert_eq!(initialized["subtype"], "success");
    assert!(initialized["response"].get("hooks_applied").is_none());
    stream.send(json!({"type":"user","message":{"role":"user","content":"/context all"}}));
    assert_eq!(stream.until("result")["local_command"], "context");
    stream.finish();
}

#[test]
fn bare_mode_uses_only_an_explicit_key_helper_when_the_environment_has_no_key() {
    let workspace = Workspace::new();
    let run = |settings: &str| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
            .env("XDG_STATE_HOME", &workspace.0)
            .args(["--bare", "-p", "--settings", settings, "Fixture task"])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    std::fs::create_dir_all(workspace.path(".claude")).unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        json!({"apiKeyHelper":"touch implicit-helper; printf fixture-key"}).to_string(),
    )
    .unwrap();
    let missing = run("{}");
    assert!(
        text(&missing)
            .1
            .contains("Bare mode requires ANTHROPIC_API_KEY"),
        "{:?}",
        text(&missing)
    );
    let explicit = run(r#"{"apiKeyHelper":"touch explicit-helper; printf fixture-key"}"#);
    assert!(
        text(&explicit).1.contains("cannot build request"),
        "{:?}",
        text(&explicit)
    );
    assert!(!workspace.path("implicit-helper").exists());
    assert!(workspace.path("explicit-helper").exists());
    assert!(!text(&explicit).1.contains("fixture-key"));
}

#[test]
fn simple_environment_defaults_to_an_unrecorded_system_prompt() {
    let workspace = Workspace::new();
    let session = workspace.path("simple.jsonl");
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CODE_SIMPLE", "1")
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
        .env("XDG_STATE_HOME", &workspace.0)
        .args(["-p", "--session"])
        .arg(&session)
        .args([
            "--system-prompt",
            "Unrecorded launch prompt.",
            "Fixture task.",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        text(&output).1.contains("cannot build request"),
        "{:?}",
        text(&output)
    );
    let saved = noa_code_agent::Session::read(&session).unwrap();
    assert!(saved.context.system_prompt_unrecorded);
    assert!(!saved.config.system.contains("Unrecorded launch prompt."));
}
