use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::run_on_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn pinned_gateway_model_picker_selects_the_deployment_for_a_friendly_name() {
    let workspace = Workspace::new();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("ANTHROPIC_DEFAULT_SONNET_MODEL", "studio")
        .env("ANTHROPIC_DEFAULT_SONNET_MODEL_NAME", "Studio Sonnet");
    let settings = json!({
        "availableModels": ["claude-opus-5-5", "studio"],
        "env": {"ANTHROPIC_DEFAULT_SONNET_MODEL_DESCRIPTION": "Studio deployment"}
    })
    .to_string();
    let mut step = 0;
    let output = drive_terminal(
        command,
        &["--plain", "--settings", &settings],
        true,
        move |text| {
            let reply = match step {
                0 => (terminal_prompt(text, "noa-code> ")?, "/model\n".into()),
                1 => {
                    let end = terminal_prompt(text, "Choose a number to save")?;
                    let screen = String::from_utf8_lossy(&text[..end]);
                    let number = screen
                        .lines()
                        .find_map(|line| {
                            let (number, caption) = line.trim().split_once(". ")?;
                            caption.starts_with("Studio Sonnet").then_some(number)
                        })
                        .expect("labeled pinned model entry");
                    (end, format!("s {number}\n"))
                }
                _ => (terminal_prompt(text, "noa-code> ")?, "/exit\n".into()),
            };
            step += 1;
            Some(reply)
        },
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Studio deployment"), "{screen}");
    assert!(screen.contains("Set model to `studio`"), "{screen}");
}

#[test]
fn a_host_managed_provider_uses_launch_credentials_and_endpoint() {
    let workspace = Workspace::new();
    let settings = json!({"env": {
        "ANTHROPIC_BASE_URL": "http://127.0.0.1:9",
        "ANTHROPIC_API_KEY": "invalid\nsettings-key-marker",
        "ANTHROPIC_AUTH_TOKEN": "invalid\nsettings-token-marker",
        "ANTHROPIC_CUSTOM_HEADERS": "Authorization: invalid\u{200b}settings-header-marker"
    }});
    let run = |bare, host_managed, key: Option<&str>| {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_CONFIG_HOME", &workspace.0)
            .env("ANTHROPIC_BASE_URL", "invalid launch endpoint")
            .env(
                "CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST",
                if host_managed { "yes" } else { "0" },
            )
            .current_dir(&workspace.0);
        if let Some(key) = key {
            command.env("ANTHROPIC_API_KEY", key);
        }
        if bare {
            command.arg("--bare");
        }
        command
            .args([
                "-p",
                "--no-session-persistence",
                "--settings",
                &settings.to_string(),
                "Gateway request",
            ])
            .output()
            .unwrap()
    };
    for bare in [false, true] {
        let enabled = run(bare, true, Some("launch-key-fixture"));
        assert!(
            text(&enabled).1.contains("cannot build request"),
            "{enabled:?}"
        );
        let missing = run(bare, true, None);
        let diagnostic = text(&missing).1;
        assert!(
            diagnostic.contains(if bare {
                "Bare mode requires ANTHROPIC_API_KEY"
            } else {
                "No ANTHROPIC_API_KEY is configured"
            }),
            "{diagnostic}"
        );
        let disabled = run(bare, false, Some("launch-key-fixture"));
        assert!(
            text(&disabled).1.contains("Invalid ANTHROPIC_API_KEY"),
            "{disabled:?}"
        );
    }
}

#[test]
fn a_host_managed_provider_keeps_its_model_environment() {
    let workspace = Workspace::new();
    let settings = json!({
        "model": "settings-model-fixture",
        "env": {
            "ANTHROPIC_MODEL": "env-model-fixture",
            "ANTHROPIC_DEFAULT_SONNET_MODEL": "env-alias-fixture"
        }
    });
    for (host_managed, launch_model, flag, expected) in [
        ("0", Some("launch-model-fixture"), None, "env-model-fixture"),
        (
            "1",
            Some("launch-model-fixture"),
            None,
            "launch-model-fixture",
        ),
        ("1", None, None, "settings-model-fixture"),
        ("1", None, Some("sonnet"), "claude-sonnet-5-5"),
    ] {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("ANTHROPIC_API_KEY", "launch-key-fixture")
            .env("ANTHROPIC_BASE_URL", "invalid launch endpoint")
            .env("CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST", host_managed)
            .args([
                "-p",
                "--no-session-persistence",
                "--verbose",
                "--output-format",
                "stream-json",
                "--settings",
                &settings.to_string(),
            ]);
        if let Some(model) = launch_model {
            command.env("ANTHROPIC_MODEL", model);
        }
        if let Some(model) = flag {
            command.args(["--model", model]);
        }
        let output = command.arg("Gateway request").output().unwrap();
        let (stdout, stderr) = text(&output);
        let init = stdout
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|event| event["subtype"] == "init")
            .unwrap_or_else(|| panic!("{stdout}\n{stderr}"));
        assert_eq!(init["model"], expected);
    }
}

#[test]
fn resume_slash_command_uses_gateway_auth_from_the_saved_sessions_project() {
    use noa_code_agent::{Session, SessionConfig};

    let origin = Workspace::new();
    let destination = Workspace::new();
    for (workspace, token) in [
        (&origin, "origin-token-fixture"),
        (&destination, "destination-token-fixture"),
    ] {
        std::fs::create_dir(workspace.path(".claude")).unwrap();
        std::fs::write(
            workspace.path(".claude/settings.json"),
            json!({"env": {
                "ANTHROPIC_BASE_URL": "not a URL",
                "ANTHROPIC_AUTH_TOKEN": token
            }})
            .to_string(),
        )
        .unwrap();
    }
    let path = destination.path("resume.jsonl");
    drop(
        Session::create(
            &path,
            SessionConfig {
                cwd: destination.0.clone(),
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                effort: "medium".into(),
                permissions: "workspace-write".into(),
                compaction: true,
                system: "Saved gateway session.".into(),
                agent: None,
            },
        )
        .unwrap(),
    );
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&origin.0)
        .env("XDG_CONFIG_HOME", &origin.0)
        .env("XDG_STATE_HOME", &origin.0);
    let session = origin.path("new.jsonl");
    let output = run_on_terminal(
        command,
        &[
            "repl",
            "--plain",
            "--trust-project-instructions",
            "--setting-sources",
            "project",
            "--session",
            session.to_str().unwrap(),
        ],
        &format!("/resume {}\n/export resumed.md\n/exit\n", path.display()),
    );
    assert!(output.status.success(), "{output:?}");
    let (_, stderr) = text(&output);
    assert!(!stderr.contains("Cannot open session"), "{stderr}");
    assert!(destination.path("resumed.md").is_file(), "{stderr}");
}

#[test]
fn print_extra_body_uses_the_configured_env_and_sends_only_the_effective_fields() {
    let server = FakeAnthropic::answering(&["ok"]);
    let workspace = Workspace::new();
    let settings = json!({"env":{"CLAUDE_CODE_EXTRA_BODY":r#"{"inference_geo":"us","metadata":{"user_id":"fixture"}}"#}});
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env(
            "CLAUDE_CODE_EXTRA_BODY",
            r#"{"inference_geo":"global","temperature":1}"#,
        )
        .args([
            "-p",
            "--trust-project-instructions",
            "--settings",
            &settings.to_string(),
            "hello",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["inference_geo"], "us");
    assert_eq!(requests[0]["metadata"]["user_id"], "fixture");
    assert!(requests[0].get("temperature").is_none());
}
