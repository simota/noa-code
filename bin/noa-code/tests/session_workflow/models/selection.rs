use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn model_picker_can_select_an_allowed_gateway_model_from_its_cached_catalog() {
    let workspace = Workspace::new();
    let config = workspace.path("user-config");
    let cache = config.join("cache/noa-code");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({
            "availableModels": ["claude-opus-5-5", "gateway/anthropic.preview"]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(cache.join("gateway-models.json"), json!({
        "endpoint": "http://127.0.0.1:9/v1/models",
        "data": [
            {"id": "gateway/anthropic.preview", "display_name": "Gateway Preview", "description": "Fixture description"},
            {"id": "claude-denied-fixture", "display_name": "Denied gateway model"}
        ]
    }).to_string()).unwrap();

    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY", "1")
        .env("CLAUDE_CODE_GATEWAY_MODEL_DISCOVERY_TIMEOUT_MS", "50");
    let mut step = 0;
    let output = drive_terminal(command, &["--plain"], true, move |text| {
        let reply = match step {
            0 => (terminal_prompt(text, "noa-code> ")?, "/model\n".into()),
            1 => {
                let end = terminal_prompt(text, "Choose a number to save")?;
                let screen = String::from_utf8_lossy(&text[..end]);
                let number = screen
                    .lines()
                    .find_map(|line| {
                        let (number, caption) = line.trim().split_once(". ")?;
                        caption.starts_with("Gateway Preview").then_some(number)
                    })
                    .expect("labeled gateway picker entry");
                (end, format!("s {number}\n"))
            }
            _ => (terminal_prompt(text, "noa-code> ")?, "/exit\n".into()),
        };
        step += 1;
        Some(reply)
    });
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Gateway Preview"));
    assert!(screen.contains("Fixture description"));
    assert!(screen.contains("Set model to `gateway/anthropic.preview`"));
    assert!(!screen.contains("Denied gateway model"));
}

#[test]
fn custom_model_option_accepts_a_literal_id_and_respects_the_allowlist() {
    let workspace = Workspace::new();
    let model = "vendor model@preview";
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("ANTHROPIC_CUSTOM_MODEL_OPTION", model)
            .env("ANTHROPIC_CUSTOM_MODEL_OPTION_NAME", "Vendor Preview")
            .env(
                "ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION",
                "Manual deployment",
            );
        command
    };
    let retried = terminal_sequence_with_stdout(
        command(),
        &["--plain"],
        &[
            ("noa-code> ", "/model\n"),
            ("Choose a number to save", "99\n"),
            ("Choose a number from 1 to ", ""),
            ("Choose a number to save", "\n"),
            ("noa-code> ", "/exit\n"),
        ],
        true,
    );
    assert!(retried.status.success(), "{}", text(&retried).1);

    let mut step = 0;
    let output = drive_terminal(command(), &["--plain"], true, move |text| {
        let reply = match step {
            0 => (terminal_prompt(text, "noa-code> ")?, "/model\n".into()),
            1 => {
                let end = terminal_prompt(text, "Choose a number to save")?;
                let screen = String::from_utf8_lossy(&text[..end]);
                let number = screen
                    .lines()
                    .find_map(|line| {
                        let (number, caption) = line.trim().split_once(". ")?;
                        caption.starts_with("Vendor Preview").then_some(number)
                    })
                    .expect("custom model picker entry");
                (end, format!("s {number}\n"))
            }
            _ => (terminal_prompt(text, "noa-code> ")?, "/exit\n".into()),
        };
        step += 1;
        Some(reply)
    });
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Manual deployment"));
    assert!(screen.contains(&format!("Set model to `{model}`")));

    let blocked = command()
        .args([
            "-p",
            "--no-session-persistence",
            "--settings",
            r#"{"availableModels":["claude-opus-5-5"]}"#,
            "--model",
            model,
            "Ask the custom model",
        ])
        .output()
        .unwrap();
    assert!(!blocked.status.success());
    let (_, diagnostic) = text(&blocked);
    assert!(
        diagnostic.contains(&format!("Model \"{model}\" is restricted")),
        "{diagnostic}"
    );
}

#[test]
fn model_override_targets_can_be_selected_by_name_from_the_cli() {
    let workspace = Workspace::new();
    let settings = json!({
        "modelOverrides": {
            "claude-sonnet-4-6": "studio",
            "claude-opus-4-7": "restricted",
            "claude-opus-4-6": "sonnet"
        },
        "modelPicker": {"options": [{"model": "studio", "label": "Studio"}]},
        "availableModels": ["claude-sonnet-4-6", "claude-sonnet-5-5", "claude-opus-5-5"]
    })
    .to_string();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint");
    let mut replies = [
        "/model sonnet\n",
        "/model studio\n",
        "/model restricted\n",
        "/exit\n",
    ]
    .into_iter();
    let output = drive_terminal(
        command,
        &["--plain", "--settings", &settings],
        true,
        move |text| Some((terminal_prompt(text, "noa-code> ")?, replies.next()?.into())),
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("Set model to `claude-sonnet-5-5`"),
        "{screen}"
    );
    assert!(screen.contains("Set model to `studio`"), "{screen}");
    assert!(
        screen.contains("Model restricted is unavailable"),
        "{screen}"
    );

    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--verbose",
            "--settings",
            &settings,
            "--model",
            "restricted",
            "/effort status",
        ])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    let events = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(events[0]["model"], "claude-opus-5-5");
    assert_eq!(
        events[1]["model_restriction"]["requested_model"],
        "restricted"
    );
}

#[test]
fn print_model_confirmation_checks_literal_ids_and_accepts_local_choices() {
    let workspace = Workspace::new();
    let settings = r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"fixture","ANTHROPIC_BASE_URL":"http://127.0.0.1:9","ANTHROPIC_CUSTOM_MODEL_OPTION":"private model"},"modelPicker":{"options":[{"model":"tenant/registered","label":"Registered"}]}}"#;
    for (command, expected) in [
        (
            "/model sonet",
            "Network error. Please check your internet connection · model not changed",
        ),
        (
            "/model claude-sonnet-4-6",
            "Network error. Please check your internet connection · model not changed",
        ),
        (
            "/model tenant/model name",
            "Network error. Please check your internet connection · model not changed",
        ),
        ("/model SONNET", "Set model to `claude-sonnet-5-5`"),
        ("/model private model", "Set model to `private model`"),
        (
            "/model tenant/registered",
            "Set model to `tenant/registered`",
        ),
    ] {
        let output = noa_code_in_state(
            None,
            &[
                "-p",
                "--no-session-persistence",
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--settings",
                settings,
                "--model",
                "opus",
                command,
            ],
            "",
            None,
            Some(&workspace.0),
        );
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{command}\n{stdout}\n{stderr}");
        assert!(
            stdout.starts_with(expected),
            "{command}\n{stdout}\n{stderr}"
        );
    }
}
