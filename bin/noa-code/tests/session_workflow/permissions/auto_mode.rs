use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::run_on_terminal;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn auto_mode_permissions_editor_updates_personal_rules_and_preserves_other_settings() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        r#"{"outputStyle":"Default","autoMode":{"hard_deny":["Personal restriction"]}}"#,
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:1")
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_CONFIG_HOME", workspace.path("xdg"))
        .env("XDG_STATE_HOME", workspace.path("state"));
    let output = run_on_terminal(
        command,
        &[
            "--plain",
            "--settings",
            r#"{"autoMode":{"environment":["Invocation infrastructure"]}}"#,
        ],
        "/permissions auto-mode set environment [\"$defaults\",\"Personal infrastructure\"]\n/permissions auto-mode show\n/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Saved personal auto mode settings"),
        "{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("Invocation infrastructure"),
        "{stdout}\n{stderr}"
    );
    let saved: Value =
        serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({
            "outputStyle":"Default",
            "autoMode":{"hard_deny":["Personal restriction"],"environment":["$defaults","Personal infrastructure"]}
        })
    );
}

#[test]
fn auto_mode_reset_requires_confirmation_and_only_removes_personal_auto_mode() {
    let workspace = Workspace::new();
    let user = workspace.path("config");
    std::fs::create_dir(&user).unwrap();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    let project = workspace.path(".claude/settings.json");
    let project_settings = r#"{"autoMode":{"allow":["Project rule"]}}"#;
    std::fs::write(&project, project_settings).unwrap();
    let personal = user.join("settings.json");
    let personal_settings =
        r#"{"model":"sonnet","autoMode":{"allow":["Personal rule"],"classifyAllShell":true}}"#;
    std::fs::write(&personal, personal_settings).unwrap();
    let run = |arguments: &[&str]| {
        noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &user)
            .env("XDG_CONFIG_HOME", workspace.path("xdg"))
            .env("XDG_STATE_HOME", workspace.path("state"))
            .args([
                "--settings",
                r#"{"autoMode":{"allow":["Invocation rule"]}}"#,
            ])
            .args(arguments)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let cancelled = run(&["auto-mode", "reset"]);
    let (stdout, stderr) = text(&cancelled);
    assert!(cancelled.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Reset auto mode configuration to defaults?"),
        "{stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(&personal).unwrap(),
        personal_settings
    );

    let reset = run(&["auto-mode", "reset", "--yes"]);
    assert!(reset.status.success(), "{}", text(&reset).1);
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&personal).unwrap()).unwrap(),
        json!({"model":"sonnet"})
    );
    assert_eq!(std::fs::read_to_string(&project).unwrap(), project_settings);
    let config = run(&["auto-mode", "config"]);
    assert!(config.status.success(), "{}", text(&config).1);
    assert_eq!(
        serde_json::from_slice::<Value>(&config.stdout).unwrap()["allow"],
        json!(["Invocation rule"])
    );
    let repeated = run(&["auto-mode", "reset", "-y"]);
    assert!(repeated.status.success(), "{}", text(&repeated).1);
    assert!(text(&repeated).0.contains("already at defaults"));
}

#[test]
fn auto_mode_critique_with_only_defaults_requires_no_provider() {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path("config")).unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        r#"{"autoMode":{"allow":["$defaults"],"classifyAllShell":true}}"#,
    )
    .unwrap();
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_CONFIG_HOME", workspace.path("xdg"))
        .env("XDG_STATE_HOME", workspace.path("state"))
        .args(["auto-mode", "critique", "--model", "haiku"])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("No custom auto mode rules found"),
        "{stdout}"
    );
}

#[test]
fn auto_mode_cli_prints_filtered_defaults_and_combines_the_effective_rules() {
    let workspace = Workspace::new();
    let user = workspace.path("config");
    std::fs::create_dir(&user).unwrap();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    std::fs::write(
        user.join("settings.json"),
        r#"{"autoMode":{"environment":["personal infrastructure"]}}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        r#"{"autoMode":{"environment":["untrusted project infrastructure"]}}"#,
    )
    .unwrap();
    let run = |arguments: &[&str]| {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &user)
            .env("XDG_CONFIG_HOME", workspace.path("xdg"))
            .env("XDG_STATE_HOME", workspace.path("state"))
            .args(arguments)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let defaults = run(&["auto-mode", "defaults", "--label", "dEsTrUcTiVe"]);
    assert_eq!(defaults["soft_deny"].as_array().unwrap().len(), 1);
    assert_eq!(defaults["allow"], json!([]));
    assert_eq!(defaults["environment"], json!([]));
    let config = run(&[
        "--settings",
        r#"{"autoMode":{"environment":["flag infrastructure"]}}"#,
        "auto-mode",
        "config",
    ]);
    assert_eq!(
        config["environment"],
        json!(["personal infrastructure", "flag infrastructure"])
    );
}
