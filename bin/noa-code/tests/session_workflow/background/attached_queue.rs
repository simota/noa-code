use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[test]
fn attached_chat_queue_accepts_a_rebound_shortcut_while_the_worker_is_busy() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "3245b7b4-f8c5-49ac-9ff2-5747cdb9d875";
    let hooks = hook_completing_during_edit(&workspace);
    std::fs::write(
        state.path("keybindings.json"),
        json!({"bindings":[{"context":"Chat","bindings":{
            "ctrl+k":"chat:queueSubmit"
        }}]})
        .to_string(),
    )
    .unwrap();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let started = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--model",
            "sonnet",
            "--settings",
            &hooks,
            "--",
            "first prompt",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    let mut steps = VecDeque::from([
        ("noa-code> ", "/color red\x0b"),
        ("Message queued.", ""),
        ("Session color set to: red", "\x1a"),
    ]);
    let attached = drive_terminal(command(), &["attach", id], false, move |screen| {
        let (marker, keys) = steps.front().copied()?;
        let end = terminal_prompt(screen, marker)?;
        steps.pop_front();
        if marker == "Message queued." {
            assert!(!finished.exists());
            std::fs::write(&release, "").unwrap();
        }
        Some((end, keys.into()))
    });
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let screen = text(&attached).1;
    assert!(attached.status.success(), "{screen}");
    let completion = screen.find("The worker completed its hook.").unwrap();
    let effect = screen.find("Session color set to: red").unwrap();
    assert!(completion < effect, "{screen}");
}

#[test]
fn attached_and_peek_model_controls_apply_before_the_running_turn_finishes() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "48fd87ef-ca0a-4d18-bf14-4fb45d1de06a";
    let prompt_log = workspace.path("prompts");
    std::fs::write(
        workspace.path("hold-hook.sh"),
        r#"cat >> prompts
printf '\n' >> prompts
touch hook-started
tries=0
while [ ! -f release ] && [ "$tries" -lt 250 ]; do
    sleep .02
    tries=$((tries + 1))
done
touch hook-finished
printf '%s\n' '{"decision":"block","reason":"Held turn finished."}'
"#,
    )
    .unwrap();
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"sh ./hold-hook.sh"
    }]}]}})
    .to_string();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let launch = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--name",
            "Hold a turn",
            "--model",
            "sonnet",
            "--settings",
            &settings,
            "first prompt",
        ])
        .output()
        .unwrap();
    assert!(launch.status.success(), "{}", text(&launch).1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !workspace.path("hook-started").exists() {
        assert!(Instant::now() < deadline, "prompt hook did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let attached = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "/model haiku\r"),
            ("Set model to `haiku`", "\x1a"),
        ],
    );
    assert!(attached.status.success(), "{}", text(&attached).1);
    assert!(!workspace.path("hook-finished").exists());
    let release = workspace.path("release");
    let finished = workspace.path("hook-finished");
    let mut steps = VecDeque::from([
        ("Hold a turn  ·  ", "\x1b[B "),
        ("Reply › ", "/effort low\r"),
        ("Set effort level to low", ""),
        ("Held turn finished.", "\x1b"),
        ("New task › ", "\x1b"),
    ]);
    let peek = drive_terminal(command(), &["agents"], false, move |screen| {
        let (marker, keys) = steps.front().copied()?;
        let end = terminal_prompt(screen, marker)?;
        steps.pop_front();
        if marker == "Set effort level to low" {
            assert!(!finished.exists());
            std::fs::write(&release, "").unwrap();
        }
        Some((end, keys.into()))
    });
    let stop = command().args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{}", text(&stop).1);
    assert!(peek.status.success(), "{}", text(&peek).1);
    let saved =
        noa_code_agent::Session::read(&state.path(&format!("noa-code/sessions/{id}/print.jsonl")))
            .unwrap();
    assert_eq!(saved.config.model, "haiku");
    assert_eq!(saved.config.effort, "low");
    let settings: Value =
        serde_json::from_slice(&std::fs::read(state.path("settings.json")).unwrap()).unwrap();
    assert_eq!(settings["model"], "haiku");
    assert_eq!(
        settings["modelSettings"]["claude-haiku-5-5"]["effortLevel"],
        "low"
    );
    let prompts = std::fs::read_to_string(prompt_log).unwrap();
    assert!(
        !prompts.contains("/model") && !prompts.contains("/effort"),
        "{prompts}"
    );
}
