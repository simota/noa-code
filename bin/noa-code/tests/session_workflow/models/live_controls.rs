use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::Write;
use std::process::Stdio;

#[test]
fn print_fast_reports_availability_and_honors_launch_opt_in() {
    let workspace = Workspace::new();
    for (args, expected) in [
        (
            vec!["-p", "/fast on"],
            "Fast mode unavailable: Fast mode is not available in the Agent SDK",
        ),
        (
            vec!["-p", "--settings", r#"{"fastMode":true}"#, "/fast off"],
            "Fast mode OFF",
        ),
        (
            vec![
                "-p",
                "--settings",
                r#"{"fastMode":true}"#,
                "--model",
                "sonnet",
                "/fast on",
            ],
            "Fast mode ON · Switched to claude-opus-5-5",
        ),
    ] {
        let output = noa_code_command(None, None)
            .env("CLAUDE_CONFIG_DIR", &workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("CLAUDE_CODE_DISABLE_FAST_MODE")
            .current_dir(&workspace.0)
            .args(args)
            .output()
            .unwrap();
        let stdout = text(&output).0;
        assert!(output.status.success(), "{:?}", text(&output));
        assert!(stdout.contains(expected), "{stdout}");
    }
    assert!(!workspace.path("settings.json").exists());
}

#[test]
fn model_and_effort_commands_apply_while_the_prompt_hook_is_running() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let release = workspace.path("release");
    std::fs::write(
        workspace.path("hold-hook.sh"),
        r#"cat >/dev/null
tries=0
while [ ! -f release ] && [ "$tries" -lt 150 ]; do
    sleep .02
    tries=$((tries + 1))
done
printf '%s\n' '{"decision":"block","reason":"Held prompt finished."}'
"#,
    )
    .unwrap();
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"sh ./hold-hook.sh"
    }]}]}});
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let mut steps = VecDeque::from([
        ("Working · /btw", "/fast\r"),
        ("Space toggle", " \r"),
        (
            "Fast mode ON · Switched to claude-opus-5-5",
            "/model haiku\r/effort low\r",
        ),
        ("Set effort level to low", ""),
        ("Enter send", "/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--model",
            "sonnet",
            "--settings",
            &settings.to_string(),
            "--",
            "initial prompt",
        ],
        true,
        move |screen| {
            let (marker, input) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            steps.pop_front();
            if marker == "Set effort level to low" {
                std::fs::write(&release, "").unwrap();
            }
            Some((end, input.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let fast = screen
        .find("Fast mode ON · Switched to claude-opus-5-5")
        .unwrap();
    let model = screen.find("Set model to `haiku`").unwrap();
    let effort = screen.find("Set effort level to low").unwrap();
    let finish = screen.find("Held prompt finished.").unwrap();
    assert!(
        fast < model && model < effort && effort < finish,
        "{screen}"
    );
    assert!(screen.contains("Fast mode OFF"), "{screen}");
}

#[test]
fn interactive_model_and_effort_commands_save_only_the_selected_preferences() {
    let workspace = Workspace::new();
    let user = Workspace::new();
    let settings_path = user.path("settings.json");
    std::fs::write(
        &settings_path,
        r#"{"verbose":true,"modelSettings":{"claude-opus-5-5":{"effortLevel":"low"}}}"#,
    )
    .unwrap();
    let mut child = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("XDG_CONFIG_HOME", &user.0)
        .env("XDG_STATE_HOME", &user.0)
        .env("CLAUDE_CONFIG_DIR", &user.0)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .args(["--plain", "--provider", "anthropic"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"/model sonnet\n/effort medium\n/effort max\n/exit\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let settings: Value = serde_json::from_slice(&std::fs::read(settings_path).unwrap()).unwrap();
    assert_eq!(
        settings,
        json!({
            "verbose":true,
            "model":"claude-sonnet-5-5",
            "modelSettings":{
                "claude-opus-5-5":{"effortLevel":"low"},
                "claude-sonnet-5-5":{"effortLevel":"medium"}
            }
        })
    );
}

#[test]
fn streaming_model_switch_applies_to_the_next_request_and_resumes_without_rewriting_history() {
    let workspace = Workspace::new();
    let path = workspace.path("conversation.jsonl");
    let server = FakeAnthropic::answering(&["First answer.", "Second answer.", "Third answer."]);
    let frames = [
        "first task",
        "/effort xhigh",
        "/model sonnet",
        "second task",
    ]
    .map(|content| json!({"type":"user","message":{"role":"user","content":content}}));
    let input = frames
        .iter()
        .map(|frame| format!("{frame}\n"))
        .collect::<String>();
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--session",
            path.to_str().unwrap(),
            "--model",
            "opus",
            "--effort",
            "low",
            "--settings",
            r#"{"maxEffortLevel":"high"}"#,
        ],
        &input,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let journal = std::fs::read(&path).unwrap();
    let output = noa_code(
        Some(&server),
        &["-p", "--resume", path.to_str().unwrap(), "third task"],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(std::fs::read(&path).unwrap().starts_with(&journal));
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    for (request, model, effort, message_count) in [
        (&requests[0], "claude-opus-5-5", "low", 1),
        (&requests[1], "claude-sonnet-5-5", "high", 3),
        (&requests[2], "claude-sonnet-5-5", "high", 5),
    ] {
        assert_eq!(request["model"], model);
        assert_eq!(request["output_config"]["effort"], effort);
        assert_eq!(request["messages"].as_array().unwrap().len(), message_count);
    }
}
