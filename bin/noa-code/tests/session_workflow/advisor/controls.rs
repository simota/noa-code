use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::terminal::drive_terminal_with_input;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn sdk_advisor_command_changes_the_next_request_and_saves_the_default() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["With advisor.", "Without advisor."]);
    let settings = workspace.path("settings.json");
    std::fs::write(
        &settings,
        r#"{"advisorModel":"sonnet","effortLevel":"low"}"#,
    )
    .unwrap();
    let child = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--model",
            "sonnet",
            "--no-session-persistence",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stream = PrintStream::attach(child);
    let mut send = |input: &str| {
        stream.send(json!({"type":"user","message":{"role":"user","content":input}}));
        stream.until("result")["result"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert!(send("/advisor").contains("claude-sonnet-5-5"));
    assert!(send("/advisor opus").contains("Advisor set to claude-opus-5-5"));
    let saved = serde_json::from_slice::<Value>(&std::fs::read(&settings).unwrap()).unwrap();
    assert_eq!(saved, json!({"advisorModel":"opus","effortLevel":"low"}));
    assert_eq!(send("Review this"), "With advisor.");
    assert!(send("/advisor off").contains("Advisor off"));
    assert_eq!(send("Review this again"), "Without advisor.");
    assert!(send("/advisor").contains("Advisor off"));
    stream.finish();
    let saved = serde_json::from_slice::<Value>(&std::fs::read(&settings).unwrap()).unwrap();
    assert_eq!(saved, json!({"effortLevel":"low"}));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0]["tools"].as_array().unwrap().contains(
            &json!({"type":"advisor_20260301","name":"advisor","model":"claude-opus-5-5"})
        )
    );
    assert!(
        requests[1]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool["name"] != "advisor")
    );
    assert!(!requests[1]["messages"].to_string().contains("/advisor"));
}

#[test]
fn sdk_advisor_is_discoverable_only_when_enabled() {
    let workspace = Workspace::new();
    for switch in [
        None,
        Some("CLAUDE_CODE_DISABLE_ADVISOR_TOOL"),
        Some("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS"),
    ] {
        let settings = switch.map_or_else(
            || "{}".to_owned(),
            |switch| json!({"env":{(switch):"1"}}).to_string(),
        );
        let mut stream = PrintStream::offline(
            &workspace,
            &["--no-session-persistence", "--settings", &settings],
        );
        let expected = switch.is_none();
        let check_catalog = |commands: &Value| {
            let commands = commands.as_array().unwrap();
            assert!(commands.iter().any(|entry| entry["name"] == "model"));
            assert_eq!(
                commands.iter().any(|entry| entry["name"] == "advisor"),
                expected,
                "{commands:?}"
            );
        };
        let initialized = stream.control("init", json!({"subtype":"initialize"}));
        assert_eq!(initialized["subtype"], "success");
        check_catalog(&initialized["response"]["commands"]);
        let reload = stream.control("plugins", json!({"subtype":"reload_plugins"}));
        assert_eq!(reload["subtype"], "success");
        check_catalog(&reload["response"]["commands"]);
        stream.send(json!({"type":"user","message":{"role":"user","content":"/advisor"}}));
        let init = stream.until("system");
        assert_eq!(init["subtype"], "init");
        assert_eq!(
            init["slash_commands"]
                .as_array()
                .unwrap()
                .contains(&json!("advisor")),
            expected
        );
        let result = stream.until("result");
        assert_eq!(result["local_command"], "advisor");
        let notice = if expected {
            "Advisor off"
        } else {
            "advisor is unavailable"
        };
        assert!(
            result["result"].as_str().unwrap().contains(notice),
            "{result}"
        );
        stream.finish();
    }
}

#[test]
fn terminal_advisor_disabled_is_hidden_in_completion_and_help() {
    let workspace = Workspace::new();
    let state = Workspace::new();
    let output = terminal_sequence_with_stdout(
        diff_panel_command(&workspace, &state),
        &[
            "--trust-project-instructions",
            "--settings",
            r#"{"env":{"CLAUDE_CODE_DISABLE_ADVISOR_TOOL":"1"}}"#,
        ],
        &[
            ("Enter send", "/ad"),
            ("/add-dir", "\x15/help\r"),
            ("[General]  Commands  Custom commands", "\t"),
            ("↓ focus commands", "\x1b"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("/advisor"), "{screen}");
}

#[test]
fn terminal_advisor_picker_saves_and_turns_off_the_selection() {
    let workspace = Workspace::new();
    let state = Workspace::new();
    let settings = state.path("settings.json");
    std::fs::write(&settings, r#"{"advisorModel":"opus","effortLevel":"low"}"#).unwrap();
    let mut steps = [
        ("Trust this workspace", "\x1b[B\r"),
        ("Enter send", "/advisor\r"),
        ("No advisor", "\x1b[A\r"),
        ("Advisor off", "/exit\r"),
    ]
    .into_iter()
    .peekable();
    let output = drive_terminal_with_input(
        diff_panel_command(&workspace, &state),
        &["--trust-project-instructions", "--model", "sonnet"],
        true,
        move |screen| {
            let (prompt, keys) = *steps.peek()?;
            let mut end = terminal_prompt(screen, prompt)?;
            if prompt == "Advisor off" {
                end += terminal_prompt(&screen[end..], "Enter send")?;
            }
            steps.next();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Advisor off"), "{screen}");
    let saved = serde_json::from_slice::<Value>(&std::fs::read(&settings).unwrap()).unwrap();
    assert_eq!(saved, json!({"effortLevel":"low"}));
}

#[test]
fn terminal_advisor_startup_describes_the_current_pairing() {
    for (model, advisor, disabled, expected) in [
        (
            "claude-sonnet-4-6",
            "claude-opus-4-8",
            false,
            Some("Experimental Advisor is on"),
        ),
        (
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            false,
            Some("Advisor is inactive on the main model"),
        ),
        ("claude-sonnet-4-6", "claude-opus-4-8", true, None),
    ] {
        let workspace = Workspace::new();
        let state = Workspace::new();
        let mut command = diff_panel_command(&workspace, &state);
        if disabled {
            command.env("CLAUDE_CODE_DISABLE_ADVISOR_TOOL", "1");
        }
        std::fs::write(
            state.path("settings.json"),
            json!({"advisorModel":advisor}).to_string(),
        )
        .unwrap();
        let output = terminal_sequence_with_stdout(
            command,
            &["--trust-project-instructions", "--model", model],
            &[("Enter send", "/exit\r")],
            true,
        );
        let screen = text(&output).1;
        assert!(output.status.success(), "{screen}");
        if let Some(notice) = expected {
            assert!(screen.contains(notice), "{screen}");
            assert!(screen.contains("more tokens"), "{screen}");
        } else {
            assert!(!screen.contains("Advisor is"), "{screen}");
        }
    }
}
