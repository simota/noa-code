use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use std::process::Output;

#[test]
fn foundry_uses_azure_cli_credentials_when_no_explicit_auth_is_configured() {
    let workspace = Workspace::new();
    let profile = workspace.path("profile");
    std::fs::create_dir(&profile).unwrap();
    let az = workspace.path("az");
    noa_code_tools::subprocess::write_executable(
        &az,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" > \"$AZ_FIXTURE_TRACE\"\nprintf 'fixture-private-stderr\\n' >&2\nexit 71\n",
    )
    .unwrap();
    let trace = workspace.path("azure-cli-args");
    let output = noa_code_command(None, None)
        .env_clear()
        .env("PATH", &workspace.0)
        .env("CLAUDE_CONFIG_DIR", &profile)
        .env("XDG_STATE_HOME", &profile)
        .env("CLAUDE_CODE_USE_FOUNDRY", "1")
        .env("ANTHROPIC_FOUNDRY_RESOURCE", "not-a-real-fixture")
        .env("AZURE_TOKEN_CREDENTIALS", "AzureCliCredential")
        .env("AZ_FIXTURE_TRACE", &trace)
        .current_dir(&workspace.0)
        .args(["--bare", "-p", "Check the Foundry connection"])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    let diagnostic = format!("{stdout}\n{stderr}");
    assert!(!output.status.success(), "{diagnostic}");
    assert!(
        diagnostic.contains("Microsoft Foundry Entra ID"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("fixture-private-stderr"));
    assert_eq!(
        std::fs::read_to_string(trace).unwrap(),
        "account get-access-token --scope https://ai.azure.com/.default --query accessToken --output tsv --only-show-errors\n"
    );
}

#[test]
fn foundry_tries_developer_credentials_in_order_and_honors_the_explicit_selector() {
    let workspace = Workspace::new();
    let profile = workspace.path("profile");
    std::fs::create_dir(&profile).unwrap();
    let trace = workspace.path("azure-cli-args");
    for executable in ["az", "pwsh", "azd"] {
        let shim = workspace.path(executable);
        noa_code_tools::subprocess::write_executable(
            &shim,
            "#!/bin/sh\nprintf '%s|%s\\n' \"${0##*/}\" \"$*\" >> \"$AZ_FIXTURE_TRACE\"\nprintf 'fixture-private-stderr\\n' >&2\nexit 71\n",
        ).unwrap();
    }
    for (selection, expected) in [
        ("dev", vec!["az", "pwsh", "azd"]),
        ("AzureDeveloperCliCredential", vec!["azd"]),
    ] {
        let output = noa_code_command(None, None)
            .env_clear()
            .env("PATH", &workspace.0)
            .env("CLAUDE_CONFIG_DIR", &profile)
            .env("XDG_STATE_HOME", &profile)
            .env("CLAUDE_CODE_USE_FOUNDRY", "1")
            .env("ANTHROPIC_FOUNDRY_RESOURCE", "not-a-real-fixture")
            .env("AZURE_TOKEN_CREDENTIALS", selection)
            .env("AZ_FIXTURE_TRACE", &trace)
            .current_dir(&workspace.0)
            .args(["--bare", "-p", "Check the Foundry connection"])
            .output()
            .unwrap();
        let (stdout, stderr) = text(&output);
        let diagnostic = format!("{stdout}\n{stderr}");
        assert!(!output.status.success(), "{diagnostic}");
        assert!(
            diagnostic.contains("AzureDeveloperCliCredential"),
            "{diagnostic}"
        );
        assert!(!diagnostic.contains("fixture-private-stderr"));
        let calls = std::fs::read_to_string(&trace).unwrap();
        std::fs::remove_file(&trace).unwrap();
        assert_eq!(
            calls
                .lines()
                .map(|line| line.split_once('|').unwrap().0)
                .collect::<Vec<_>>(),
            expected
        );
        assert!(calls.contains(
            "azd|auth token --output json --no-prompt --scope https://ai.azure.com/.default"
        ));
    }
}

#[test]
fn foundry_reads_workload_identity_from_the_projected_token_file() {
    let workspace = Workspace::new();
    let profile = workspace.path("profile");
    std::fs::create_dir(&profile).unwrap();
    let projection = workspace.path("projected-token");
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("CLAUDE_CONFIG_DIR", &profile)
            .env("XDG_STATE_HOME", &profile)
            .env("CLAUDE_CODE_USE_FOUNDRY", "1")
            .env("ANTHROPIC_FOUNDRY_RESOURCE", "not-a-real-fixture")
            .env("AZURE_TOKEN_CREDENTIALS", "WorkloadIdentityCredential")
            .env("AZURE_TENANT_ID", "tenant.onmicrosoft.com")
            .env("AZURE_CLIENT_ID", "model-client")
            .env("AZURE_FEDERATED_TOKEN_FILE", &projection)
            .env("AZURE_AUTHORITY_HOST", "http://fixture.invalid")
            .current_dir(&workspace.0)
            .args(["--bare", "-p", "Check the Foundry connection"]);
        command
    };
    let check = |output: Output, expected: &str| {
        let (stdout, stderr) = text(&output);
        let diagnostic = format!("{stdout}\n{stderr}");
        assert!(!output.status.success(), "{diagnostic}");
        assert!(diagnostic.contains(expected), "{diagnostic}");
        assert!(!diagnostic.contains("fixture-assertion"), "{diagnostic}");
    };
    check(
        command().output().unwrap(),
        "WorkloadIdentityCredential: could not read the projected token",
    );
    std::fs::write(&projection, "fixture-assertion\n").unwrap();
    check(command().output().unwrap(), "invalid AZURE_AUTHORITY_HOST");
}

#[test]
fn foundry_status_reports_the_resource_and_deployment() {
    let workspace = Workspace::new();
    let profile = workspace.path("profile");
    std::fs::create_dir(&profile).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "xterm")
        .env("CLAUDE_CONFIG_DIR", &profile)
        .env("XDG_STATE_HOME", &profile)
        .env("CLAUDE_CODE_USE_FOUNDRY", "1")
        .env("ANTHROPIC_FOUNDRY_RESOURCE", "status-resource-fixture")
        .env("ANTHROPIC_FOUNDRY_API_KEY", "status-key-fixture")
        .env("ANTHROPIC_DEFAULT_OPUS_MODEL", "team-opus-deployment")
        .current_dir(&workspace.0);
    let mut steps = [("", "/status\r"), ("status-resource-fixture", "/exit\r")]
        .into_iter()
        .peekable();
    let output = drive_terminal(
        command,
        &["--trust-project-instructions", "--model", "opus"],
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
        "API provider",
        "Microsoft Foundry",
        "Foundry resource",
        "status-resource-fixture",
        "team-opus-deployment",
    ] {
        assert!(screen.contains(expected), "missing {expected}: {screen}");
    }
    assert!(!screen.contains("status-key-fixture"));
}
