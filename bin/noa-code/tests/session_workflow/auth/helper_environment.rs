use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

const CREDENTIALS: [&str; 10] = [
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN",
    "AWS_BEARER_TOKEN_BEDROCK",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
    "OPENAI_API_KEY",
    "TYPESAFE_API_KEY",
];

fn command_with_credentials(workspace: &Workspace) -> Command {
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_CONFIG_HOME", &workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("NOA_FIXTURE_LABEL", "ordinary-label")
        .envs(CREDENTIALS.map(|name| (name, "credential-fixture")));
    command
}

fn assert_withheld(capture: &Path, diagnostics: &str) {
    let environment = std::fs::read_to_string(capture)
        .unwrap_or_else(|error| panic!("{}: {error}\n{diagnostics}", capture.display()));
    assert!(environment.contains("NOA_FIXTURE_LABEL=ordinary-label"));
    let leaked: Vec<_> = environment
        .lines()
        .filter(|line| line.contains("credential-fixture"))
        .collect();
    assert!(leaked.is_empty(), "{}: {leaked:?}", capture.display());
}

fn recording(capture: &Path, then: &str) -> String {
    format!("env > '{}'; {then}", capture.display())
}

#[test]
fn request_helpers_start_without_provider_credentials() {
    let workspace = Workspace::new();
    let key = workspace.path("key-environment");
    let headers = workspace.path("headers-environment");
    let settings = json!({
        "apiKeyHelper": recording(&key, "printf helper-key-fixture"),
        "customHeadersHelper": recording(&headers, r#"printf '{"X-Fixture":"fresh"}'"#),
    });
    let output = command_with_credentials(&workspace)
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("CLAUDE_CODE_MAX_RETRIES", "0")
        .args(["-p", "--no-session-persistence", "--settings"])
        .arg(settings.to_string())
        .arg("Helper request")
        .output()
        .unwrap();
    let diagnostics = text(&output).1;
    assert_withheld(&key, &diagnostics);
    assert_withheld(&headers, &diagnostics);
}

#[test]
fn an_mcp_headers_helper_starts_without_provider_credentials() {
    let workspace = Workspace::new();
    let capture = workspace.path("mcp-environment");
    let definition = json!({
        "type": "http",
        "url": "http://127.0.0.1:0/mcp",
        "headersHelper": recording(&capture, "exit 1"),
    })
    .to_string();
    let run = |args: &[&str]| {
        command_with_credentials(&workspace)
            .args(args)
            .output()
            .unwrap()
    };
    let added = run(&["mcp", "add-json", "--scope", "user", "fixture", &definition]);
    assert!(added.status.success(), "{:?}", text(&added));
    let checked = run(&["mcp", "get", "fixture"]);
    assert_withheld(&capture, &format!("{:?}", text(&checked)));
}

#[test]
fn plugin_source_commands_start_without_provider_credentials() {
    let workspace = Workspace::new();
    let plugin = workspace.path("plugin-environment");
    let hosted = workspace.path("marketplace-environment");
    let market = workspace.path("market");
    std::fs::create_dir_all(market.join(".claude-plugin")).unwrap();
    std::fs::write(
        market.join(".claude-plugin/marketplace.json"),
        json!({"name":"market","owner":{"name":"Fixture"},"plugins":[{
            "name":"fixture",
            "source":{"source":"command","command":recording(&plugin, "exit 1")},
        }]})
        .to_string(),
    )
    .unwrap();
    let run = |args: &[&str]| {
        command_with_credentials(&workspace)
            .args(args)
            .output()
            .unwrap()
    };
    let added = run(&["plugin", "marketplace", "add", market.to_str().unwrap()]);
    assert!(added.status.success(), "{:?}", text(&added));
    let installed = run(&["plugin", "install", "fixture@market"]);
    assert_withheld(&plugin, &format!("{:?}", text(&installed)));

    let registry = workspace.path("config/plugins/known_marketplaces.json");
    let mut known: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
    known["market"]["source"] = json!({
        "source": "url",
        "url": "https://catalog.invalid/marketplace.json",
        "headersHelper": recording(&hosted, "exit 1"),
    });
    std::fs::write(&registry, known.to_string()).unwrap();
    let updated = run(&["plugin", "marketplace", "update", "market"]);
    assert_withheld(&hosted, &format!("{:?}", text(&updated)));
}

#[test]
fn git_starts_without_provider_credentials() {
    let workspace = Workspace::new();
    let project = Workspace::new();
    project.init_git();
    std::fs::write(project.path("new.txt"), "content\n").unwrap();
    let shims = workspace.path("shims");
    std::fs::create_dir(&shims).unwrap();
    let path = std::env::var("PATH").unwrap();
    let capture = workspace.path("git.env");
    let shim = shims.join("git");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\nenv >> '{}'\nPATH='{path}' exec git \"$@\"\n",
            capture.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let server = FakeAnthropic::answering(&["The answer."]);
    let mut child = noa_code_command(Some(&server), None)
        .current_dir(&project.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .env("PATH", format!("{}:{path}", shims.display()))
        .env("NOA_FIXTURE_LABEL", "ordinary-label")
        .env("OPENAI_API_KEY", "credential-fixture")
        .args(["repl", "--plain", "--trust-project-instructions"])
        .args(["--model", "haiku"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"question\n/diff\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let (stdout, stderr) = text(&output);
    assert!(stdout.contains("+content"), "{stdout}{stderr}");
    assert_withheld(&capture, &stderr);
    let environment = std::fs::read_to_string(capture).unwrap();
    assert!(!environment.contains("ANTHROPIC_API_KEY="));
}
