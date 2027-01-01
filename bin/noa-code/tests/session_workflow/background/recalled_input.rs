use crate::support::cli::offline_command;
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
use std::time::{Duration, Instant};

#[test]
fn background_recalled_prompts_survive_detaching_and_stopping_the_worker() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "e87c42db-bdbf-48ac-b53b-34cc6ac2a237";
    let hooks = hook_completing_during_edit(&workspace);
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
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
            "hold the first prompt",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let attached = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "remote-kept\r"),
            ("Message queued.", "\x1b[A"),
            ("Queued input returned to the draft.", "\x1a"),
        ],
    );
    assert!(attached.status.success(), "{}", text(&attached).1);
    let path = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(
        saved.context.recalled_prompts,
        [(0, vec![String::from("remote-kept").into()])]
    );
    assert!(saved.messages.is_empty());

    let reattached = terminal_sequence(
        command(),
        &["attach", id],
        &[("noa-code> ", "\x1b[A"), ("noa-code> remote-kept", "\x1a")],
    );
    assert!(reattached.status.success(), "{}", text(&reattached).1);
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let reopened = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("for this background session? [y/N] ", "y\n"),
            ("noa-code> ", "\x1b[A"),
            ("noa-code> remote-kept", "\x1a"),
        ],
    );
    assert!(reopened.status.success(), "{}", text(&reopened).1);
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}

#[test]
fn background_recalled_clipboard_survives_worker_respawn_and_sends_as_an_image() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2054";
    std::fs::write(
        workspace.path("recall-image-hook.sh"),
        r#"input=$(cat)
case "$input" in
    *Hold\ for\ attached\ diff*)
        i=0
        while [ "$i" -lt 300 ]; do
            sleep 0.02
            i=$((i + 1))
        done
        ;;
esac
printf '%s\n' '{"decision":"block","reason":"Clipboard history fixture"}'
"#,
    )
    .unwrap();
    let hooks = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command",
        "command":"sh ./recall-image-hook.sh",
    }]}]}})
    .to_string();
    let command = || diff_panel_command(&workspace, &state);
    start_attached_diff_worker(command(), id, &hooks);
    let mut attached = command();
    let image = with_clipboard_fixture(&mut attached, &state);
    let recalled = terminal_sequence_with_stdout(
        attached,
        &["attach", id],
        &[
            ("noa-code> ", "Keep \x16 please\r"),
            ("Message queued.", "\x1b[A"),
            ("Queued input returned to the draft.", "\x1a"),
        ],
        true,
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(recalled.status.success(), "{}", text(&recalled).1);
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let original_run = std::fs::read_to_string(job.join("current")).unwrap();
    let path = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert!(saved.messages.is_empty());
    let (_, entries) = saved.context.recalled_prompts.last().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].text, "Keep [Image #1] please");
    let source = entries[0].clipboard.as_ref().unwrap();
    assert_eq!(source.run.as_deref(), Some(original_run.as_str()));
    let original_input = std::fs::read(job.join(format!("run-{original_run}/input"))).unwrap();
    let start = usize::try_from(source.offset).unwrap();
    let encoded: Value =
        serde_json::from_slice(&original_input[start..start + source.length]).unwrap();
    assert_eq!(
        encoded["message"]["content"][1]["source"]["data"],
        image.base64()
    );
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains(image.base64())
    );

    let restarted = command()
        .args(["respawn", id, "--trust-project-instructions"])
        .output()
        .unwrap();
    assert!(restarted.status.success(), "{}", text(&restarted).1);
    let new_run = std::fs::read_to_string(job.join("current")).unwrap();
    assert_ne!(new_run, original_run);
    let restored = terminal_sequence_with_stdout(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "\x1b[A"),
            ("Keep [Image #1] please", " again\r\x1a"),
        ],
        true,
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(restored.status.success(), "{}", text(&restored).1);
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let replayed = std::fs::read_to_string(job.join(format!("run-{new_run}/input"))).unwrap();
    let mut frames = replayed
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|frame| frame["type"] == "user");
    let replay = frames.next().expect("recalled draft was submitted");
    assert!(frames.next().is_none());
    assert_eq!(
        replay["message"]["content"],
        json!([
            {"type":"text","text":"Keep "},
            encoded["message"]["content"][1],
            {"type":"text","text":" please again"}
        ])
    );
}

#[test]
fn attached_chat_recalls_the_workers_queued_message_without_interrupting() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "8779c5c9-e184-4996-90cb-f63c81dda94f";
    std::fs::write(
        workspace.path("recall-hook.sh"),
        r#"input=$(cat)
printf '%s\n' "$input" >> attached-prompts
case "$input" in
    *recall-initial*)
        tries=0
        while [ ! -f recall-release ] && [ "$tries" -lt 250 ]; do
            sleep 0.02
            tries=$((tries + 1))
        done
        touch recall-initial-finished
        ;;
esac
printf '%s\n' '{"decision":"block","reason":"Attached recall hook finished."}'
"#,
    )
    .unwrap();
    let hooks = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"sh ./recall-hook.sh"
    }]}]}})
    .to_string();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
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
            "recall-initial",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let release = workspace.path("recall-release");
    let prompt_log = workspace.path("attached-prompts");
    let before_release = prompt_log.clone();
    let mut steps = VecDeque::from([
        ("noa-code> ", "remote-first\r"),
        ("Message queued.", "draft-tail\x1b[A"),
        ("Queued input returned to the draft.", "\r"),
        ("Message queued.", ""),
        ("Attached recall hook finished.", "\x1a"),
    ]);
    let attached = drive_terminal(command(), &["attach", id], false, move |screen| {
        let (marker, keys) = steps.front().copied()?;
        let end = terminal_prompt(screen, marker)?;
        steps.pop_front();
        if marker == "Message queued." && keys.is_empty() {
            let log = std::fs::read_to_string(&before_release).unwrap();
            assert_eq!(log.lines().count(), 1, "{log}");
            std::fs::write(&release, "").unwrap();
        }
        Some((end, keys.into()))
    });
    let screen = text(&attached).1;
    assert!(attached.status.success(), "{screen}");
    let deadline = Instant::now() + Duration::from_secs(3);
    let log = loop {
        let log = std::fs::read_to_string(&prompt_log).unwrap();
        if log.lines().count() >= 2 {
            break log;
        }
        assert!(Instant::now() < deadline, "{screen}");
        std::thread::sleep(Duration::from_millis(25));
    };
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let prompts = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["prompt"].clone())
        .collect::<Vec<_>>();
    assert_eq!(prompts, ["recall-initial", "remote-first\ndraft-tail"]);
    assert!(workspace.path("recall-initial-finished").is_file());
}

#[test]
fn attached_chat_send_now_submits_the_draft_after_existing_queued_input() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "63f3d267-654e-44e3-95a7-d7fb8b06d31b";
    std::fs::write(
        workspace.path("send-hook.sh"),
        "cat >/dev/null\ntouch send-started\nsleep 8\ntouch send-uninterrupted\n",
    )
    .unwrap();
    let hooks = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"sh ./send-hook.sh"
    }]}]}})
    .to_string();
    std::fs::write(
        state.path("keybindings.json"),
        json!({"bindings":[{"context":"Chat","bindings":{
            "ctrl+k":"chat:sendNow"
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
    let deadline = Instant::now() + Duration::from_secs(7);
    while !workspace.path("send-started").is_file() {
        assert!(Instant::now() < deadline, "the prompt hook did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    let attached = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "/color red\r"),
            ("Message queued.", "/color blue\x0b"),
            ("Session color set to: blue", "\x1a"),
        ],
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let screen = text(&attached).1;
    assert!(attached.status.success(), "{screen}");
    assert!(workspace.path("send-started").is_file());
    assert!(!workspace.path("send-uninterrupted").exists(), "{screen}");
    let first = screen.find("Session color set to: red").unwrap();
    let second = screen.find("Session color set to: blue").unwrap();
    assert!(first < second, "{screen}");
}
