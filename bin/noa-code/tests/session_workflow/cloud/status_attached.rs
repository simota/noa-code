use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use std::process::Output;

#[test]
fn vertex_status_reports_the_effective_route_in_the_terminal_and_when_attached() {
    let workspace = Workspace::new();
    let profile = workspace.path("profile");
    std::fs::create_dir(&profile).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TERM", "xterm")
            .env("CLAUDE_CONFIG_DIR", &profile)
            .env("XDG_STATE_HOME", &profile)
            .env("CLAUDE_CODE_USE_VERTEX", "1")
            .env("ANTHROPIC_VERTEX_PROJECT_ID", "status-project-fixture")
            .env(
                "ANTHROPIC_VERTEX_BASE_URL",
                "https://vertex-gateway.invalid/private-route",
            )
            .env("CLAUDE_CODE_SKIP_VERTEX_AUTH", "1")
            .env(
                "ANTHROPIC_CUSTOM_HEADERS",
                "Authorization: Bearer status-token-fixture",
            )
            .env("CLOUD_ML_REGION", "global")
            .env("VERTEX_REGION_CLAUDE_4_5_SONNET", "europe-west1")
            .current_dir(&workspace.0);
        command
    };
    let model = "claude-sonnet-4-5-20250929";
    let assert_report = |output: &Output| {
        let (stdout, stderr) = text(output);
        let screen = format!("{stdout}\n{stderr}");
        assert!(output.status.success(), "{screen}");
        for field in [
            "API provider",
            "Google Vertex AI",
            "GCP project",
            "status-project-fixture",
            "Default region",
            "global",
            "Effective region",
            "europe-west1",
            "claude-sonnet-4-5@20250929",
        ] {
            assert!(screen.contains(field), "missing {field}: {screen}");
        }
        assert!(!screen.contains("status-token-fixture"));
        assert!(!screen.contains("private-route"));
    };
    let mut foreground_steps = [("", "/status\r"), ("europe-west1", "/exit\r")]
        .into_iter()
        .peekable();
    let foreground = drive_terminal(
        command(),
        &["--trust-project-instructions", "--model", model],
        true,
        move |output| {
            let (marker, response) = *foreground_steps.peek()?;
            let start = if marker.is_empty() {
                0
            } else {
                terminal_prompt(output, marker)?
            };
            let end = terminal_prompt(&output[start..], "Enter send")?;
            foreground_steps.next();
            Some((start + end, response.into()))
        },
    );
    assert_report(&foreground);

    let id = "0da379d2-ad5d-49da-9b82-f232aa11c592";
    let launched = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--model",
            model,
            "/color blue",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{}", text(&launched).1);
    let mut attach = command();
    attach
        .env("ANTHROPIC_VERTEX_PROJECT_ID", "attaching-shell-project")
        .env("VERTEX_REGION_CLAUDE_4_5_SONNET", "asia-east1");
    let attached = terminal_sequence(
        attach,
        &["attach", id],
        &[("noa-code> ", "/status\r"), ("europe-west1", "/detach\r")],
    );
    assert_report(&attached);
    let stopped = command()
        .args(["daemon", "stop", "--any"])
        .output()
        .unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}

#[test]
fn bedrock_status_reports_the_worker_profile_region_after_attaching() {
    let workspace = Workspace::new();
    let model = "us.anthropic.claude-haiku-4-5-20251001-v1:0";
    let profile = workspace.path("profile");
    std::fs::create_dir(&profile).unwrap();
    let aws_home = workspace.path("home");
    std::fs::create_dir_all(aws_home.join(".aws")).unwrap();
    std::fs::write(
        aws_home.join(".aws/config"),
        "[profile worker]\nregion = eu-west-2\n[profile terminal]\nregion = us-west-1\n",
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &aws_home)
            .env("TERM", "xterm")
            .env("CLAUDE_CONFIG_DIR", &profile)
            .env("XDG_STATE_HOME", &profile)
            .env("CLAUDE_CODE_USE_BEDROCK", "1")
            .env("AWS_BEARER_TOKEN_BEDROCK", "bedrock-fixture")
            .env("ANTHROPIC_DEFAULT_HAIKU_MODEL", model)
            .env("ANTHROPIC_SMALL_FAST_MODEL_AWS_REGION", "ap-northeast-1")
            .env("AWS_PROFILE", "worker")
            .env(
                "AWS_SHARED_CREDENTIALS_FILE",
                workspace.path("missing-shared-keys.ini"),
            )
            .current_dir(&workspace.0);
        command
    };
    let assert_report = |output: &Output| {
        let (stdout, stderr) = text(output);
        let screen = format!("{stdout}\n{stderr}");
        assert!(output.status.success(), "{screen}");
        for field in [
            "Amazon Bedrock",
            "eu-west-2 (AWS shared config file)",
            "Effective region",
            "ap-northeast-1",
        ] {
            assert!(screen.contains(field), "missing {field}: {screen}");
        }
        assert!(!screen.contains("/.aws/config"));
    };
    let foreground = terminal_sequence(
        command(),
        &["--trust-project-instructions", "--model", model],
        &[("noa-code> ", "/status\r"), ("noa-code> ", "/exit\r")],
    );
    assert_report(&foreground);

    let id = "a17c4f68-8d31-4e25-a2be-6bf9305c7a12";
    let launched = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--model",
            model,
            "/color blue",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{}", text(&launched).1);
    let mut attach = command();
    attach
        .env("AWS_PROFILE", "terminal")
        .env("ANTHROPIC_SMALL_FAST_MODEL_AWS_REGION", "ap-southeast-2");
    let attached = terminal_sequence(
        attach,
        &["attach", id],
        &[("noa-code> ", "/status\r"), ("ap-northeast-1", "/detach\r")],
    );
    assert_report(&attached);
    let stopped = command()
        .args(["daemon", "stop", "--any"])
        .output()
        .unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}
