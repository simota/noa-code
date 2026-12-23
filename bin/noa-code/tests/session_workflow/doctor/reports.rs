use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::Value;
use std::process::Stdio;

#[test]
fn doctor_reports_each_local_configuration_issue_without_running_extensions() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let user = workspace.path("config");
    let state = workspace.path("state");
    std::fs::create_dir_all(project.join(".claude")).unwrap();
    std::fs::create_dir(&user).unwrap();
    let user_settings = user.join("settings.json");
    let project_settings = project.join(".claude/settings.json");
    let project_mcp = project.join(".mcp.json");
    let broken_user = r#"{"env":{"ANTHROPIC_API_KEY":"diagnostic-private-fixture"},"model":}"#;
    let broken_project = r#"{"model":42,"permissions":{"allow":["Bash("],"defaultMode":"invalid"},"hooks":{"UnknownEvent":[],"SessionStart":[{"hooks":[{"type":"command","command":"touch hook-ran"}]}]}}"#;
    let mcp = r#"{"mcpServers":{"broken":{"type":"stdio"},"ok":{"command":"sh","args":["-c","touch mcp-ran"]}}}"#;
    std::fs::write(&user_settings, broken_user).unwrap();
    std::fs::write(&project_settings, broken_project).unwrap();
    std::fs::write(&project_mcp, mcp).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &user)
            .env("CLAUDE_CONFIG_DIR", &user)
            .env("XDG_STATE_HOME", &state)
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .arg("--cwd")
            .arg(&project)
            .current_dir(&workspace.0);
        command
    };
    let output = command()
        .args([
            "--settings",
            r#"{"apiKeyHelper":"touch helper-ran; printf diagnostic-token-fixture"}"#,
            "doctor",
        ])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    for field in [
        "noa-code diagnostics",
        "config/settings.json: invalid JSON at line 1",
        "settings.json · model: expected a string",
        "permissions.defaultMode: invalid permission mode",
        "permissions.allow[0]: expected Tool or Tool(pattern)",
        "hooks.UnknownEvent: unknown hook event",
        ".mcp.json · mcpServers.broken: expected a command",
    ] {
        assert!(stdout.contains(field), "missing {field:?} in {stdout}");
    }
    for forbidden in [
        "diagnostic-private-fixture",
        "diagnostic-token-fixture",
        "mcpServers.ok",
        "hook-ran",
    ] {
        assert!(!stdout.contains(forbidden), "{stdout}");
        assert!(!stderr.contains(forbidden), "{stderr}");
    }
    assert!(!state.exists());
    for root in [&workspace.0, &project] {
        for marker in ["hook-ran", "mcp-ran", "helper-ran"] {
            assert!(!root.join(marker).exists());
        }
    }
    assert_eq!(
        std::fs::read_to_string(&user_settings).unwrap(),
        broken_user
    );
    assert_eq!(
        std::fs::read_to_string(&project_settings).unwrap(),
        broken_project
    );
    assert_eq!(std::fs::read_to_string(&project_mcp).unwrap(), mcp);

    let selected = command()
        .args([
            "--setting-sources",
            "project",
            "--settings",
            "{invalid",
            "doctor",
        ])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&selected);
    assert!(selected.status.success(), "{stderr}");
    assert!(stdout.contains("permissions.defaultMode"), "{stdout}");
    assert!(
        stdout.contains("Invalid JSON provided to --settings"),
        "{stdout}"
    );
    assert!(!stdout.contains("config/settings.json"), "{stdout}");
}

#[test]
fn doctor_slash_command_finishes_locally_with_json_output() {
    let workspace = Workspace::new();
    let user = workspace.path("config");
    std::fs::create_dir(&user).unwrap();
    let output = noa_code_command(None, None)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &user)
        .env("CLAUDE_CONFIG_DIR", &user)
        .env("XDG_STATE_HOME", workspace.path("state"))
        .current_dir(&workspace.0)
        .args([
            "-p",
            "--no-session-persistence",
            "--output-format",
            "json",
            "/doctor",
        ])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["is_error"], false);
    assert!(
        report["result"]
            .as_str()
            .is_some_and(|report| report.contains("noa-code diagnostics")),
        "{report}"
    );
}

#[test]
fn doctor_slash_command_reports_context_before_model_selection() {
    let workspace = Workspace::new();
    let user = workspace.path("config");
    std::fs::create_dir(&user).unwrap();
    let output = noa_code_command(None, None)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &user)
        .env("CLAUDE_CONFIG_DIR", &user)
        .env("XDG_STATE_HOME", workspace.path("state"))
        .current_dir(&workspace.0)
        .args(["repl", "--auto-route", "/checkup"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("noa-code diagnostics"), "{stdout}");
    assert!(stdout.contains("Context usage"), "{stdout}");
}
