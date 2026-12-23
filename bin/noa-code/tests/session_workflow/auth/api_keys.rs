use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn bare_print_accepts_gateway_authentication_from_custom_headers() {
    let workspace = Workspace::new();
    let run = |header: &str| {
        let config = json!({
            "env": {
                "ANTHROPIC_BASE_URL": "not a URL",
                "ANTHROPIC_CUSTOM_HEADERS": header
            }
        });
        noa_code_command(None, None)
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_CUSTOM_HEADERS")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .current_dir(&workspace.0)
            .args([
                "--bare",
                "-p",
                "--no-session-persistence",
                "--settings",
                &config.to_string(),
                "Gateway request",
            ])
            .output()
            .unwrap()
    };
    let valid = run("Authorization: Bearer fixture-only");
    assert!(!valid.status.success());
    assert!(
        text(&valid).1.contains("cannot build request"),
        "{}",
        text(&valid).1
    );
    let invalid = run("Authorization: Bearer fixture-only\nX-Tenant: private\u{200b}");
    assert!(!invalid.status.success());
    let diagnostic = text(&invalid).1;
    assert!(
        diagnostic.contains("distinct header 2 of 2: invalid value at character 8"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("fixture-only"));
    assert!(!diagnostic.contains("X-Tenant"));
}

#[test]
fn print_accepts_bearer_tokens_from_shell_and_bare_settings() {
    let workspace = Workspace::new();
    let run = |bare, token: &str| {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_CONFIG_HOME", &workspace.0)
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .current_dir(&workspace.0);
        if bare {
            let settings = json!({"env": {"ANTHROPIC_AUTH_TOKEN": token}});
            command.args(["--bare", "--settings", &settings.to_string()]);
        } else {
            command.env("ANTHROPIC_AUTH_TOKEN", token);
        }
        command
            .args(["-p", "--no-session-persistence", "Gateway request"])
            .output()
            .unwrap()
    };
    for bare in [false, true] {
        let valid = run(bare, "token-fixture");
        assert!(!valid.status.success());
        assert!(text(&valid).1.contains("cannot build request"), "{valid:?}");
        let invalid = run(bare, "token\nfixture");
        assert!(!invalid.status.success());
        let diagnostic = text(&invalid).1;
        assert!(
            diagnostic.contains("ANTHROPIC_AUTH_TOKEN: invalid character at position 6"),
            "{diagnostic}"
        );
        assert!(!diagnostic.contains("fixture"));
    }
}

#[test]
fn print_uses_the_api_key_from_settings_and_honors_an_empty_override() {
    let workspace = Workspace::new();
    let settings_path = workspace.path("settings.json");
    let run = |bare, key: &str| {
        std::fs::write(
            &settings_path,
            json!({"env": {
                "ANTHROPIC_API_KEY": key,
                "ANTHROPIC_AUTH_TOKEN": if key.is_empty() {"settings-token-fixture"} else {""},
                "ANTHROPIC_BASE_URL": "not a URL",
            }})
            .to_string(),
        )
        .unwrap();
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_CONFIG_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "invalid\nlaunch-marker")
            .current_dir(&workspace.0);
        if bare {
            command.arg("--bare");
        }
        command
            .args(["-p", "--no-session-persistence", "--settings"])
            .arg(&settings_path)
            .arg("Gateway request")
            .output()
            .unwrap()
    };
    for bare in [false, true] {
        for key in ["settings-key-fixture", ""] {
            let output = run(bare, key);
            assert!(
                text(&output).1.contains("cannot build request"),
                "{output:?}"
            );
        }
        let invalid = run(bare, "fixture\nkey-marker");
        let diagnostic = text(&invalid).1;
        assert!(
            diagnostic.contains("ANTHROPIC_API_KEY: invalid header character at position 8"),
            "{diagnostic}"
        );
        assert!(!diagnostic.contains("key-marker"));
        assert!(!diagnostic.contains("launch-marker"));
    }
}

#[test]
fn normal_print_uses_the_project_api_key_helper_when_its_credential_is_selected() {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        json!({"apiKeyHelper": "touch helper-ran; printf helper-key-marker"}).to_string(),
    )
    .unwrap();
    let run = |static_key: bool, host_managed| {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_CONFIG_HOME", &workspace.0)
            .env("ANTHROPIC_BASE_URL", "invalid launch endpoint")
            .env("CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST", host_managed)
            .args(["-p", "--no-session-persistence", "Gateway request"]);
        if static_key {
            command.env("ANTHROPIC_API_KEY", "static-key-fixture");
        }
        command.output().unwrap()
    };
    let marker = workspace.path("helper-ran");
    let hosted = run(false, "1");
    assert!(
        text(&hosted)
            .1
            .contains("No ANTHROPIC_API_KEY is configured")
    );
    let static_key = run(true, "0");
    assert!(text(&static_key).1.contains("cannot build request"));
    assert!(!marker.exists());
    let helper = run(false, "0");
    let diagnostic = text(&helper).1;
    assert!(diagnostic.contains("cannot build request"), "{diagnostic}");
    assert!(!diagnostic.contains("helper-key-marker"));
    assert!(marker.is_file());
}

#[test]
fn interactive_session_reloads_the_api_key_helper_between_requests() {
    let workspace = Workspace::new();
    let path = workspace.path("settings.json");
    let settings = |marker| {
        json!({
            "env": {
                "ANTHROPIC_BASE_URL": format!("invalid {marker} endpoint"),
                "ANTHROPIC_API_KEY": "",
            },
            "apiKeyHelper": format!("printf {marker} >> helper-runs; printf fixture-{marker}")
        })
        .to_string()
    };
    std::fs::write(&path, settings("first")).unwrap();
    let updated = settings("second");
    let changed_file = path.clone();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_CONFIG_HOME", &workspace.0)
        .env("XDG_STATE_HOME", &workspace.0);
    let mut prompts = 0;
    let output = drive_terminal(
        command,
        &["--plain", "--settings", path.to_str().unwrap()],
        false,
        move |text| {
            let end = terminal_prompt(text, "noa-code> ")?;
            prompts += 1;
            let input = match prompts {
                1 => "First request\n",
                2 => {
                    std::fs::write(&changed_file, &updated).unwrap();
                    "Second request\n"
                }
                _ => "/exit\n",
            };
            Some((end, input.into()))
        },
    );
    let diagnostic = text(&output).1;
    assert_eq!(output.status.code(), Some(1), "{diagnostic}");
    assert_eq!(
        diagnostic.matches("cannot build request").count(),
        2,
        "{diagnostic}"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("helper-runs")).unwrap_or_default(),
        "firstsecond",
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("fixture-first"));
    assert!(!diagnostic.contains("fixture-second"));
}
