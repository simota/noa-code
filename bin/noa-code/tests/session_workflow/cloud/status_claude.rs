use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn auth_status_reports_all_cloud_selections_and_redacts_custom_endpoints() {
    let workspace = Workspace::new();
    let profile = workspace.path("profile");
    std::fs::create_dir(&profile).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &profile)
            .env("CLAUDE_CONFIG_DIR", &profile)
            .env("XDG_STATE_HOME", &profile)
            .current_dir(&workspace.0);
        command
    };
    for (flag, provider) in [
        ("CLAUDE_CODE_USE_BEDROCK", "bedrock"),
        ("CLAUDE_CODE_USE_MANTLE", "mantle"),
        ("CLAUDE_CODE_USE_VERTEX", "vertex"),
        ("CLAUDE_CODE_USE_FOUNDRY", "foundry"),
        ("CLAUDE_CODE_USE_ANTHROPIC_AWS", "anthropicAws"),
        (
            "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
            "anthropicGoogleCloud",
        ),
    ] {
        let output = command()
            .env(flag, "1")
            .args(["auth", "status", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag}: {}", text(&output).1);
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["loggedIn"], true);
        assert_eq!(report["apiProvider"], provider);
        assert_eq!(report["authMethod"], "third_party");
        assert!(report.get("apiKeySource").is_none());
    }
    std::fs::write(
        profile.join("settings.json"),
        json!({"env": {
            "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD": "1",
            "CLAUDE_CODE_SKIP_ANTHROPIC_GOOGLE_CLOUD_AUTH": "1",
            "ANTHROPIC_GOOGLE_CLOUD_BASE_URL": "https://fixture-user:fixture-password@gateway.invalid/route?token=query-fixture#fragment-fixture",
            "ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID": "wrkspc_fixture",
            "GOOGLE_CLOUD_PROJECT": "project-fixture",
        }})
        .to_string(),
    )
    .unwrap();
    let output = command()
        .env("CLAUDE_CODE_USE_VERTEX", "1")
        .args(["auth", "status", "--json", "--text"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let (stdout, stderr) = text(&output);
    for expected in [
        "API provider: Claude Platform on Google Cloud",
        "Claude Platform on Google Cloud base URL: https://gateway.invalid/route",
        "Workspace ID: wrkspc_fixture",
        "GCP project: project-fixture",
        "GCP location: global",
        "Claude Platform on Google Cloud auth skipped",
    ] {
        assert!(stdout.contains(expected), "{stdout}");
    }
    for hidden in [
        "fixture-user",
        "fixture-password",
        "query-fixture",
        "fragment-fixture",
    ] {
        assert!(!stdout.contains(hidden));
        assert!(!stderr.contains(hidden));
    }
}

#[test]
fn claude_google_cloud_uses_adc_in_print_mode_and_keeps_gateway_status_on_attach() {
    let workspace = Workspace::new();
    let profile = workspace.path("profile");
    let bin = workspace.path("bin");
    let trace = workspace.path("gcloud-calls");
    std::fs::create_dir(&profile).unwrap();
    std::fs::create_dir(&bin).unwrap();
    let gcloud = bin.join("gcloud");
    noa_code_tools::subprocess::write_executable(
        &gcloud,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$GOOGLE_ADC_FIXTURE_LOG\"\nprintf '%s\\n' 'private-diagnostic-fixture' >&2\nexit 17\n",
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("TERM", "xterm")
            .env("CLAUDE_CONFIG_DIR", &profile)
            .env("XDG_STATE_HOME", &profile)
            .env("GOOGLE_ADC_FIXTURE_LOG", &trace)
            .env("CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD", "1")
            .env("CLAUDE_CODE_USE_VERTEX", "1")
            .env("GOOGLE_CLOUD_PROJECT", "gcp-fixture")
            .env("ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID", "wrkspc_fixture")
            .current_dir(&workspace.0);
        command
    };

    let printed = command()
        .args(["--bare", "-p", "--model", "sonnet", "Google Cloud fixture"])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&printed);
    let diagnostic = format!("{stdout}\n{stderr}");
    assert!(
        diagnostic.contains("Claude Platform on Google Cloud ADC via gcloud"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("private-diagnostic-fixture"));
    assert_eq!(
        std::fs::read_to_string(&trace).unwrap(),
        "auth application-default print-access-token\n"
    );

    let mut launch = command();
    launch
        .env("CLAUDE_CODE_SKIP_ANTHROPIC_GOOGLE_CLOUD_AUTH", "1")
        .env(
            "ANTHROPIC_GOOGLE_CLOUD_BASE_URL",
            "https://google-gateway.invalid/route?client=query-fixture",
        );
    let id = "42538265-46e8-44d8-9e4c-e1352d62daa8";
    let started = launch
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--model",
            "sonnet",
            "/color blue",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let mut attach = command();
    attach.env(
        "ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID",
        "wrkspc_attaching_shell",
    );
    let attached = terminal_sequence(
        attach,
        &["attach", id],
        &[("noa-code> ", "/status\r"), ("wrkspc_fixture", "/detach\r")],
    );
    let stopped = command()
        .args(["daemon", "stop", "--any"])
        .output()
        .unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let (stdout, stderr) = text(&attached);
    let screen = format!("{stdout}\n{stderr}");
    assert!(attached.status.success(), "{screen}");
    for expected in [
        "Claude Platform on Google Cloud",
        "wrkspc_fixture",
        "gcp-fixture",
        "global",
        "google-gateway.invalid/route",
        "Delegated to gateway",
        "claude-sonnet-5-5",
    ] {
        assert!(screen.contains(expected), "missing {expected}: {screen}");
    }
    assert!(!screen.contains("wrkspc_attaching_shell"));
    assert!(!screen.contains("query-fixture"));
}

#[test]
fn claude_aws_status_reports_workspace_region_and_the_selected_model() {
    let workspace = Workspace::new();
    let profile = workspace.path("profile");
    std::fs::create_dir(&profile).unwrap();
    let command = |base: &str| {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TERM", "xterm")
            .env("CLAUDE_CONFIG_DIR", &profile)
            .env("XDG_STATE_HOME", &profile)
            .env("CLAUDE_CODE_USE_ANTHROPIC_AWS", "1")
            .env("CLAUDE_CODE_SKIP_ANTHROPIC_AWS_AUTH", "1")
            .env("ANTHROPIC_AWS_WORKSPACE_ID", "wrkspc_fixture")
            .env("ANTHROPIC_AWS_BASE_URL", base)
            .env("ANTHROPIC_AUTH_TOKEN", "proxy-token-fixture")
            .env("AWS_REGION", "us-east-2")
            .current_dir(&workspace.0);
        command
    };
    let mut steps = [("", "/status\r"), ("wrkspc_fixture", "/exit\r")]
        .into_iter()
        .peekable();
    let output = drive_terminal(
        command("https://aws-proxy.invalid/route?client=query-fixture"),
        &["--trust-project-instructions", "--model", "sonnet"],
        true,
        move |output| {
            let (marker, response) = *steps.peek()?;
            let start = if marker.is_empty() {
                0
            } else {
                terminal_prompt(output, marker)?
            };
            let end = terminal_prompt(&output[start..], "Enter send")?;
            steps.next();
            Some((start + end, response.into()))
        },
    );
    let (stdout, stderr) = text(&output);
    let screen = format!("{stdout}\n{stderr}");
    assert!(output.status.success(), "{screen}");
    for expected in [
        "Claude Platform on AWS",
        "wrkspc_fixture",
        "us-east-2",
        "aws-proxy.invalid/route",
        "Delegated to gateway",
        "claude-sonnet-4-6",
    ] {
        assert!(screen.contains(expected), "missing {expected}: {screen}");
    }
    assert!(!screen.contains("proxy-token-fixture"));
    assert!(!screen.contains("query-fixture"));

    let id = "9f9d3fe5-a99d-4277-98b2-228986dd60fc";
    let started = command("")
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--model",
            "sonnet",
            "/color blue",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let mut attach = command("");
    attach.env("ANTHROPIC_AWS_WORKSPACE_ID", "wrkspc_attaching_shell");
    let attached = terminal_sequence(
        attach,
        &["attach", id],
        &[("noa-code> ", "/status\r"), ("wrkspc_fixture", "/detach\r")],
    );
    let stopped = command("")
        .args(["daemon", "stop", "--any"])
        .output()
        .unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let (stdout, stderr) = text(&attached);
    let screen = format!("{stdout}\n{stderr}");
    assert!(attached.status.success(), "{screen}");
    for expected in [
        "Claude Platform on AWS",
        "wrkspc_fixture",
        "Delegated to gateway",
        "claude-sonnet-4-6",
    ] {
        assert!(screen.contains(expected), "missing {expected}: {screen}");
    }
    assert!(!screen.contains("wrkspc_attaching_shell"));
    assert!(!screen.contains("proxy-token-fixture"));
}

#[test]
fn mantle_status_reports_standalone_and_combined_routes_with_their_default_models() {
    let workspace = Workspace::new();
    let profile = workspace.path("profile");
    std::fs::create_dir(&profile).unwrap();
    for (invoke, provider_name, model) in [
        ("0", "Amazon Bedrock (Mantle)", "anthropic.claude-sonnet-5"),
        (
            "1",
            "Amazon Bedrock + Amazon Bedrock (Mantle)",
            "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
        ),
    ] {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TERM", "xterm")
            .env("CLAUDE_CONFIG_DIR", &profile)
            .env("XDG_STATE_HOME", &profile)
            .env("CLAUDE_CODE_USE_BEDROCK", invoke)
            .env("CLAUDE_CODE_USE_MANTLE", "1")
            .env("AWS_REGION", "us-east-1")
            .env("AWS_BEARER_TOKEN_BEDROCK", "status-fixture-key")
            .current_dir(&workspace.0);
        let mut steps = [("", "/status\r"), ("Amazon Bedrock", "/exit\r")]
            .into_iter()
            .peekable();
        let output = drive_terminal(
            command,
            &["--trust-project-instructions", "--model", "sonnet"],
            true,
            move |output| {
                let (marker, response) = *steps.peek()?;
                let start = if marker.is_empty() {
                    0
                } else {
                    terminal_prompt(output, marker)?
                };
                let end = terminal_prompt(&output[start..], "Enter send")?;
                steps.next();
                Some((start + end, response.into()))
            },
        );
        let (stdout, stderr) = text(&output);
        let screen = format!("{stdout}\n{stderr}");
        assert!(output.status.success(), "{screen}");
        for expected in [provider_name, "us-east-1", model] {
            assert!(screen.contains(expected), "missing {expected}: {screen}");
        }
        assert!(!screen.contains("status-fixture-key"));
    }
}
