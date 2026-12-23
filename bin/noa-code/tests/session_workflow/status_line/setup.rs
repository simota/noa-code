use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;

#[test]
fn print_cloud_setup_wizards_report_they_require_a_terminal() {
    for command in ["/setup-bedrock", "/setup-vertex"] {
        let output = noa_code(None, &["-p", command], "");
        let (report, stderr) = text(&output);
        assert!(output.status.success(), "{stderr}");
        assert!(
            report.contains(&format!("{command} isn't available in this environment.")),
            "{report}"
        );
    }
}

#[test]
fn print_statusline_setup_reports_it_requires_interactive_review() {
    let output = noa_code(None, &["-p", "/statusline show the model"], "");
    let (report, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(
        report.contains("/statusline isn't available in this environment."),
        "{report}"
    );
}

#[test]
fn status_line_reloads_and_refreshes_while_waiting_for_input() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let settings = config.join("settings.json");
    let document = |line: &str| {
        json!({"disableAgentView":true,"statusLine":{
            "type":"command", "command":format!("printf '%s\\n' '{line}'")
        }})
        .to_string()
    };
    std::fs::write(&settings, document("INITIAL CUSTOM LINE")).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("TERM", "xterm");
    let mut copied = false;
    let result = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ],
        true,
        move |screen| {
            if !copied {
                let end = terminal_prompt(screen, "INITIAL CUSTOM LINE")?;
                let next = settings.with_extension("next");
                std::fs::write(&next, json!({"disableAgentView":true,"statusLine":{
                    "type":"command","refreshInterval":1,
                    "command":"if test -e status-ran; then printf 'REFRESHED CUSTOM LINE\\n'; else touch status-ran; printf 'UPDATED CUSTOM LINE\\n'; fi"
                }}).to_string()).unwrap();
                std::fs::rename(next, &settings).unwrap();
                copied = true;
                Some((end, String::new()))
            } else {
                terminal_prompt(screen, "REFRESHED CUSTOM LINE").map(|end| (end, "/exit\r".into()))
            }
        },
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    assert!(screen.contains("UPDATED CUSTOM LINE"), "{screen}");
}

#[test]
fn configured_status_line_updates_while_the_prompt_hook_is_running() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let settings = config.join("settings.json");
    let document = |line: &str| {
        json!({"disableAgentView":true,"statusLine":{
            "type":"command", "command":format!("cat > status.json; printf '%s\\n' '{line}'")
        },"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":
            r#"cat > submitted.json
while test ! -f release-prompt; do sleep 0.05; done
printf '%s\n' '{"decision":"block","reason":"Fixture released the working prompt."}'"#
        }]}]}})
        .to_string()
    };
    std::fs::write(&settings, document("BEFORE STATUS RELOAD")).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("TERM", "xterm");
    let mut steps = VecDeque::from([
        ("BEFORE STATUS RELOAD", ""),
        ("AFTER STATUS RELOAD", ""),
        ("Fixture released the working prompt.", ""),
        ("● Ready", "Check the interrupt\r"),
        ("Working · /btw", "\x1b"),
        ("the turn was stopped before its prompt was checked", ""),
        ("● Ready", "\x03\x03"),
    ]);
    let status = workspace.path("status.json");
    let submitted = workspace.path("submitted.json");
    let release = workspace.path("release-prompt");
    let result = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
            "Check the working status",
        ],
        true,
        move |screen| {
            let (marker, keys) = *steps.front()?;
            let end = terminal_prompt(screen, marker)?;
            match marker {
                "BEFORE STATUS RELOAD" => {
                    let next = settings.with_extension("next");
                    std::fs::write(&next, document("AFTER STATUS RELOAD")).unwrap();
                    std::fs::rename(next, &settings).unwrap();
                }
                "AFTER STATUS RELOAD" => {
                    let load = |path| -> Value {
                        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
                    };
                    let active = load(&status);
                    let submitted = load(&submitted);
                    assert_eq!(active["prompt_id"], submitted["prompt_id"]);
                    assert_eq!(active["prompt_id"].as_str().unwrap().len(), 36);
                    std::fs::write(&release, "").unwrap();
                }
                "● Ready" if keys == "Check the interrupt\r" => {
                    std::fs::remove_file(&release).unwrap();
                }
                "● Ready" => {
                    assert!(terminal_prompt(&screen[..end], "› Check the interrupt\r\n").is_some());
                }
                _ => {}
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    assert!(screen.contains("AFTER STATUS RELOAD"), "{screen}");
    assert!(
        screen.contains("Fixture released the working prompt."),
        "{screen}"
    );
    assert!(
        screen.contains("the turn was stopped before its prompt was checked"),
        "{screen}"
    );
}
