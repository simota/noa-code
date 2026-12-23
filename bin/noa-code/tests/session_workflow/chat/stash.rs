use crate::support::cli::noa_code_command;
use crate::support::cli::offline_command;
use crate::support::cli::private;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::diff_fixtures::start_attached_diff_worker;
use crate::support::renderer_fixtures::with_clipboard_fixture;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;

#[test]
fn chat_stash_restores_the_cursor_and_shell_input() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let draft = "!printf '%s' left-right > stash-result";
    let stash = format!("{}\x13", "\x1b[D".repeat("right > stash-result".len()));
    let mut steps = VecDeque::from([
        ("Enter send", draft.to_owned()),
        (draft, stash),
        ("Draft stashed", "\x13".into()),
        ("Draft restored", "middle-\r".into()),
    ]);
    let result = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            r#"{"respondToBashCommands":false}"#,
        ],
        true,
        move |screen| {
            if let Some((marker, _)) = steps.front() {
                let end = terminal_prompt(screen, marker)?;
                return Some((end, steps.pop_front().unwrap().1));
            }
            let shell = terminal_prompt(screen, "! printf '%s' left-middle-right > stash-result")?;
            let end = shell + terminal_prompt(&screen[shell..], "Enter send")?;
            Some((end, "/exit\r".into()))
        },
    );
    let screen = text(&result).1;
    assert!(result.status.success(), "{screen}");
    assert_eq!(
        std::fs::read_to_string(workspace.path("stash-result")).unwrap(),
        "left-middle-right"
    );
}

#[test]
fn attached_stash_restores_clipboard_and_cursor_after_worker_restart() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2055";
    let settings = hook_completing_during_edit(&workspace);
    let command = || diff_panel_command(&workspace, &state);
    start_attached_diff_worker(command(), id, &settings);
    let mut attached = command();
    let image = with_clipboard_fixture(&mut attached, &state);
    let stored = terminal_sequence_with_stdout(
        attached,
        &["attach", id],
        &[
            (
                "noa-code> ",
                "前\x1b[200~omit-first\x1b[201~\x16\x1b[200~omit-last\x1b[201~後\x1b[D\x13",
            ),
            ("Draft stashed", "\x1a"),
        ],
        true,
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stored.status.success(), "{}", text(&stored).1);
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let original_run = std::fs::read_to_string(job.join("current")).unwrap();
    let path = job.join("prompt-stash.json");
    assert!(private(&path));
    let bytes = std::fs::read(&path).unwrap();
    let record: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(record["text"], "前[Image #1]後");
    assert_eq!(record["cursor"], 11);
    assert_eq!(record["images"][0]["data"], image.base64());
    assert!(!String::from_utf8_lossy(&bytes).contains("omit-"));

    let restarted = command()
        .args(["respawn", id, "--trust-project-instructions"])
        .output()
        .unwrap();
    assert!(restarted.status.success(), "{}", text(&restarted).1);
    let run = std::fs::read_to_string(job.join("current")).unwrap();
    assert_ne!(run, original_run);
    let restored = terminal_sequence_with_stdout(
        command(),
        &["attach", id],
        &[("noa-code> ", "\x13"), ("Draft restored", "編集\r\x1a")],
        true,
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    let screen = text(&restored).1;
    assert!(restored.status.success(), "{screen}");
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    assert!(!path.exists());
    let input = std::fs::read_to_string(job.join(format!("run-{run}/input"))).unwrap();
    let mut prompts = input
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|frame| frame["type"] == "user");
    let prompt = prompts.next().expect("restored stash was sent");
    assert!(prompts.next().is_none());
    assert_eq!(
        prompt["message"]["content"],
        json!([
            {"type":"text","text":"前"},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":image.base64()}},
            {"type":"text","text":"編集後"}
        ])
    );
}

#[test]
fn attached_stash_survives_worker_restart_with_its_cursor_and_typed_text() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "9849e8fc-4ce6-4de2-a80f-b06838147a6a";
    std::fs::write(
        state.path(".claude.json"),
        json!({"projects":{
            workspace.0.to_str().unwrap(): {"hasTrustDialogAccepted":true}
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        state.path("keybindings.json"),
        json!({"bindings":[{"context":"Chat","bindings":{
            "ctrl+s":null, "ctrl+k":"chat:stash"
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
            "/autocompact",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let stored = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "/color ed"),
            (
                "noa-code> /color ed",
                "\x13\x1b[D\x1b[D\x1b[200~discard-this\x1b[201~\x0b",
            ),
            ("Draft stashed", "\x0b"),
            ("noa-code> /color discard-thised", "\x0b"),
            ("Draft stashed", "\x1a"),
        ],
    );
    assert!(stored.status.success(), "{}", text(&stored).1);
    let stash_path = state.path(&format!(
        "noa-code/background-sessions/{id}/prompt-stash.json"
    ));
    assert!(private(&stash_path));
    assert!(
        !std::fs::read_to_string(&stash_path)
            .unwrap()
            .contains("discard-this")
    );
    let restarted = command()
        .args(["respawn", id, "--trust-project-instructions"])
        .output()
        .unwrap();
    assert!(restarted.status.success(), "{}", text(&restarted).1);
    let restored = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "\x0b"),
            ("Draft restored", "r\r"),
            ("Session color set to: red", "stopped-draft"),
            ("noa-code> stopped-draft", "\x0b"),
            ("Draft stashed", "\x1a"),
        ],
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let screen = text(&restored).1;
    assert!(restored.status.success(), "{screen}");
    assert!(screen.contains("noa-code> /color ed"), "{screen}");
    assert!(!screen.contains("discard-this"), "{screen}");

    let reopened = terminal_sequence_with_stdout(
        command(),
        &["attach", id],
        &[("noa-code> ", "\x0b"), ("noa-code> stopped-draft", "\x1a")],
        true,
    );
    let screen = text(&reopened).1;
    assert!(reopened.status.success(), "{screen}");
    assert!(screen.contains("stopped-draft"), "{screen}");
    assert!(!stash_path.exists());
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}

#[test]
fn working_stash_restores_a_draft_after_the_turn_finishes() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let mut steps = VecDeque::from([
        ("Working · /btw", "working-draft"),
        ("working-draft", "\x13"),
        ("Draft stashed", ""),
        ("Enter send", "\x13"),
        ("Draft restored", "\x03\x03"),
    ]);
    let result = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            &hooks,
            "--",
            "first prompt",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            steps.pop_front();
            if marker == "Draft stashed" {
                std::fs::write(&release, "").unwrap();
            }
            Some((end, keys.into()))
        },
    );
    let screen = text(&result).1;
    assert!(result.status.success(), "{screen}");
    let after_stashing = screen.split_once("Draft stashed").unwrap().1;
    assert!(after_stashing.contains("working-draft"), "{screen}");
    assert!(
        after_stashing.contains("The worker completed its hook."),
        "{screen}"
    );
}
