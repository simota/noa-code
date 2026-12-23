use crate::support::cli::noa_code;
use crate::support::cli::text;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn terminal_sandbox_changes_local_mode_and_retry_policy() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let local = workspace.path(".claude/settings.local.json");
    std::fs::create_dir(local.parent().unwrap()).unwrap();
    std::fs::write(
        &local,
        r#"{"sandbox":{"failIfUnavailable":true},"theme":"dark"}"#,
    )
    .unwrap();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        &[
            ("Enter send", "/sandbox\r"),
            ("Sandbox · Mode", "\x1b[B"),
            ("› Regular permissions", "\x1b[B\r"),
            ("Auto-allow sandboxed Bash ·", "\x1b[C"),
            ("Sandbox · Overrides", "\x1b[B"),
            ("› Require sandboxed execution", "\r\x1b[C"),
            ("Unsandboxed retry · Disabled", "\x1b"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let saved: Value = serde_json::from_slice(&std::fs::read(local).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"sandbox":{
        "failIfUnavailable":true,"enabled":true,"autoAllowBashIfSandboxed":true,"allowUnsandboxedCommands":false
    },"theme":"dark"})
    );
}

#[test]
fn terminal_sandbox_respects_command_line_settings() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let output_directory = state.path("sandbox-output");
    std::fs::create_dir(&output_directory).unwrap();
    let sandbox = json!({"sandbox":{
        "enabled":true,"failIfUnavailable":true,
        "filesystem":{"allowWrite":[output_directory],"denyWrite":[state.path("read-only")]},
        "network":{"strictAllowlist":true}
    }})
    .to_string();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &sandbox,
            "--resume",
            path.to_str().unwrap(),
        ],
        &[
            ("Enter send", "/sandbox\r"),
            ("Sandbox · Mode", "\x1b[C\x1b[C"),
            ("Sandbox · Config", "\x1b"),
            ("Enter send", "/sandbox show\r"),
            ("Local sandbox settings are read-only", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Unsandboxed retry · Disabled"), "{screen}");
    assert!(screen.contains("Sandbox write path ·"), "{screen}");
    assert!(screen.contains("Sandbox write denial ·"), "{screen}");
    assert!(
        screen.contains("Configured sandbox · Available"),
        "{screen}"
    );
    assert!(
        screen.contains("Startup · Sandbox required when enabled"),
        "{screen}"
    );
    assert!(
        screen.contains("Network · Empty strict allowlist"),
        "{screen}"
    );
    assert!(!workspace.path(".claude/settings.local.json").exists());
}

#[test]
fn print_fails_at_startup_only_when_the_enabled_sandbox_is_required() {
    let workspace = Workspace::new();
    for (enabled, required) in [(true, true), (true, false), (false, true)] {
        let sandbox = json!({"sandbox":{
            "enabled":enabled, "failIfUnavailable":required,
            "network":{"allowedDomains":["fixture.invalid"]}
        }})
        .to_string();
        let output = noa_code(
            None,
            &[
                "-p",
                "--no-session-persistence",
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--trust-project-instructions",
                "--settings",
                &sandbox,
                "/sandbox",
            ],
            "",
        );
        let (stdout, stderr) = text(&output);
        if enabled && required {
            assert!(!output.status.success(), "{stdout}");
            assert!(
                stderr.contains("Sandbox is required but unavailable"),
                "{stderr}"
            );
            assert!(
                stderr.contains("unsupported sandbox settings: network.allowedDomains"),
                "{stderr}"
            );
        } else {
            assert!(output.status.success(), "{stderr}");
        }
    }
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
#[test]
fn print_required_sandbox_probes_the_effective_filesystem_rules() {
    let workspace = Workspace::new();
    let sandbox = r#"{"sandbox":{"enabled":true,"failIfUnavailable":true,"filesystem":{"denyWrite":["./future-private"]}}}"#;
    let output = noa_code(
        None,
        &[
            "-p",
            "--no-session-persistence",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--trust-project-instructions",
            "--settings",
            sandbox,
            "/sandbox",
        ],
        "",
    );
    let (_, stderr) = text(&output);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("Sandbox is required but unavailable"),
        "{stderr}"
    );
    assert!(
        stderr.contains("Landlock cannot exclude a denied path"),
        "{stderr}"
    );
}
