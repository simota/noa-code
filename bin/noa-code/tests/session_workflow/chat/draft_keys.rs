use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;

#[test]
fn chat_prompt_edits_the_draft_with_single_keys_and_chords() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    for (bindings, keys) in [
        (json!({}), "\x07"),
        (json!({}), "\x18\x05"),
        (
            json!({
                "ctrl+g":null,
                "ctrl+x ctrl+e":null,
                "ctrl+k ctrl+e":"chat:externalEditor"
            }),
            "\x07\x18\x05\x0b\x05",
        ),
    ] {
        std::fs::write(
            state.path("keybindings.json"),
            json!({"bindings":[{"context":"Chat","bindings":bindings}]}).to_string(),
        )
        .unwrap();
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("TERM", "xterm")
            .env(
                "VISUAL",
                "sh -c 'test \"$(cat \"$1\")\" = before-editor-draft && printf after-editor-draft > \"$1\"' editor",
            )
            .current_dir(&workspace.0);
        let result = terminal_sequence_with_stdout(
            command,
            &["--trust-project-instructions"],
            &[
                ("Enter send", "before-editor-draft"),
                ("before-editor-draft", keys),
                ("after-editor-draft", "\x03\x03"),
            ],
            true,
        );
        let screen = text(&result).1;
        assert!(result.status.success(), "{screen}");
        assert!(screen.contains("after-editor-draft"), "{keys:?}: {screen}");
    }
}

#[test]
fn kill_agents_shortcut_confirms_and_stops_two_subagents_while_working() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let settings = held_subagent_settings(&workspace);
    let release = workspace.path("editor-opened");
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env_remove("CLAUDE_CODE_DISABLE_AGENT_VIEW")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let mut steps = VecDeque::from([
        ("Enter send", "/subtask First held fork\r"),
        (
            "Background subagent started.",
            "/subtask Second held fork\r",
        ),
        ("Background subagent started.", "Hold the parent turn\r"),
        ("Working · /btw", "keep draft\x18\x0b"),
        ("Repeat the shortcut within 3s", "\x18\x0b"),
        ("Stop requested for 2 background subagents.", ""),
        ("The worker completed its hook.", ""),
        ("Model request failed: protocol: cannot build request:", ""),
        ("› keep draft", "\x03/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            &settings,
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let mut end = terminal_prompt(screen, marker)?;
            if marker == "Background subagent started." {
                end += terminal_prompt(&screen[end..], "Enter send")?;
            }
            if marker == "Stop requested for 2 background subagents." {
                std::fs::write(&release, "").unwrap();
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert_eq!(output.status.code(), Some(1), "{screen}");
    assert!(screen.contains("First held fork (stopped)"), "{screen}");
    assert!(screen.contains("Second held fork (stopped)"), "{screen}");
    assert!(!screen.contains("Queued: keep draft"), "{screen}");
}

#[test]
fn kill_agents_shortcut_uses_the_attached_workers_task_registry() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "97aa31ef-92dd-49fc-a6c1-f978a973b679";
    let settings = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Chat","bindings":{
            "ctrl+x ctrl+k":null,"f8":"chat:killAgents"
        }}]}"#,
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env_remove("CLAUDE_CODE_DISABLE_AGENT_VIEW")
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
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
            &settings,
            "Hold the attached parent turn",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let mut stage = 0;
    let output = drive_terminal(command(), &["attach", id], false, move |screen| {
        let (end, keys) = match stage {
            0 => (terminal_prompt(screen, "noa-code> ")?, "draft\x1b[19~"),
            1 => {
                let end = terminal_prompt(screen, "No running background subagents.")?;
                std::fs::write(&release, "").unwrap();
                (end, "")
            }
            2 => {
                let done = terminal_prompt(screen, "The worker completed its hook.")?;
                (
                    done + terminal_prompt(&screen[done..], "noa-code> draft")?,
                    "\x1a",
                )
            }
            _ => return None,
        };
        stage += 1;
        Some((end, keys.to_owned()))
    });
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("Message queued."), "{screen}");
}

fn held_subagent_settings(workspace: &Workspace) -> String {
    let mut value: Value = serde_json::from_str(&hook_completing_during_edit(workspace)).unwrap();
    value["hooks"]["SubagentStart"] = json!([{"matcher":"fork","hooks":[
        {"type":"command","command":"cat >/dev/null; sleep 6; exit 2"}
    ]}]);
    value.to_string()
}
