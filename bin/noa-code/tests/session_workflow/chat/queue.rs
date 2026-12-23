use crate::support::cli::noa_code_command;
use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;

#[test]
fn working_chat_queues_messages_in_order_and_routes_local_commands() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let prompt_log = workspace.path("queued-prompts");
    std::fs::write(
        state.path("keybindings.json"),
        json!({"bindings":[{"context":"Chat","bindings":{
            "ctrl+k":"chat:queueSubmit"
        }}]})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        workspace.path("queue-hook.sh"),
        r#"input=$(cat)
printf '%s\n' "$input" >> queued-prompts
case "$input" in
    *queue-initial*)
        tries=0
        while [ ! -f queue-release ] && [ "$tries" -lt 250 ]; do
            sleep 0.02
            tries=$((tries + 1))
        done
        ;;
esac
printf '%s\n' '{"decision":"block","reason":"Queue hook finished."}'
"#,
    )
    .unwrap();
    let hooks = json!({
        "respondToBashCommands":false,
        "hooks":{"UserPromptSubmit":[{"hooks":[{
            "type":"command","command":"sh ./queue-hook.sh"
        }]}]}
    })
    .to_string();
    let release = workspace.path("queue-release");
    let log_before_release = prompt_log.clone();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let mut steps = VecDeque::from([
        ("Working · /btw", "queue-first\x18\r"),
        ("Queued: queue-first", "queue-second\r"),
        (
            "Queued: queue-second",
            "!printf queued > queue-result\x18\r",
        ),
        ("Queued: !printf queued > queue-result", ""),
        ("! printf queued > queue-result", ""),
        ("Enter send", "Inspect @queue-res"),
        ("Tab: @queue-result", "\x0b"),
        ("Queue hook finished.", ""),
        ("Enter send", "\x04\x04"),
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
            "queue-initial",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            steps.pop_front();
            if marker == "Queued: !printf queued > queue-result" {
                let log = std::fs::read_to_string(&log_before_release).unwrap();
                assert_eq!(log.lines().count(), 1, "{log}");
                std::fs::write(&release, "").unwrap();
            }
            Some((end, keys.into()))
        },
    );
    let screen = text(&result).1;
    assert!(result.status.success(), "{screen}");
    let log = std::fs::read_to_string(prompt_log).unwrap();
    let prompts = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["prompt"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        prompts,
        [
            "queue-initial",
            "queue-first",
            "queue-second",
            "Inspect @queue-res"
        ]
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("queue-result")).unwrap(),
        "queued"
    );
}

#[test]
fn recalled_prompts_can_be_recovered_individually_after_reopening_the_session() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let transcript = state.path("recall.jsonl");
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
        command
    };
    let mut steps = VecDeque::from([
        ("Working · /btw", "unsent-first\r"),
        ("Queued: unsent-first", "unsent-second\r"),
        ("Queued: unsent-second", "\x1b[A"),
        ("Queued input returned to the draft.", ""),
        ("Enter send", "\x03\x03"),
    ]);
    let first = drive_terminal(
        command(),
        &[
            "--session",
            transcript.to_str().unwrap(),
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            &hooks,
            "--",
            "recall-history-initial",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            steps.pop_front();
            if marker == "Queued input returned to the draft." {
                std::fs::write(&release, "").unwrap();
            }
            Some((end, keys.into()))
        },
    );
    assert!(first.status.success(), "{}", text(&first).1);
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    assert!(saved.messages.is_empty());
    let reopened = terminal_sequence_with_stdout(
        command(),
        &["--resume", transcript.to_str().unwrap()],
        &[
            ("Enter send", "\x1b[A"),
            ("› unsent-second", "\x1b[A"),
            ("› unsent-first", "\x03\x03"),
        ],
        true,
    );
    assert!(reopened.status.success(), "{}", text(&reopened).1);
}

#[test]
fn working_chat_recalls_queued_messages_ahead_of_the_draft_and_leaves_the_shell_queued() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let prompt_log = workspace.path("recalled-prompts");
    std::fs::write(
        workspace.path("recall-hook.sh"),
        r#"input=$(cat)
printf '%s\n' "$input" >> recalled-prompts
case "$input" in
    *recall-initial*)
        tries=0
        while [ ! -f recall-release ] && [ "$tries" -lt 250 ]; do
            sleep 0.02
            tries=$((tries + 1))
        done
        ;;
esac
printf '%s\n' '{"decision":"block","reason":"Recall hook finished."}'
"#,
    )
    .unwrap();
    let hooks = json!({
        "respondToBashCommands":false,
        "hooks":{"UserPromptSubmit":[{"hooks":[{
            "type":"command","command":"sh ./recall-hook.sh"
        }]}]}
    })
    .to_string();
    let release = workspace.path("recall-release");
    let cursor = format!("{}\x1b[A", "\x1b[D".repeat("right".len()));
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let mut steps = VecDeque::from([
        ("Working · /btw", "first-held\r"),
        (
            "Queued: first-held",
            "!printf shell-held > recall-shell\x18\r",
        ),
        ("Queued: !printf shell-held > recall-shell", "second-held\r"),
        ("Queued: second-held", "draft-left-right"),
        ("draft-left-right", ""),
        ("Queued input returned to the draft.", "middle-\r"),
        ("Queued: first-held", ""),
        ("! printf shell-held > recall-shell", ""),
        ("Recall hook finished.", ""),
        ("Enter send", "\x04\x04"),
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
            "recall-initial",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            steps.pop_front();
            if marker == "Queued: first-held" && keys.is_empty() {
                std::fs::write(&release, "").unwrap();
            }
            let response = if marker == "draft-left-right" {
                cursor.clone()
            } else {
                keys.to_owned()
            };
            Some((end, response))
        },
    );
    let screen = text(&result).1;
    assert!(result.status.success(), "{screen}");
    let log = std::fs::read_to_string(prompt_log).unwrap();
    let prompts = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["prompt"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        prompts,
        [
            "recall-initial",
            "first-held\nsecond-held\ndraft-left-middle-right"
        ]
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("recall-shell")).unwrap(),
        "shell-held"
    );
}

#[test]
fn working_chat_send_now_interrupts_and_processes_the_shell_and_messages_in_order() {
    for shortcut in ["\x18\x13", "\x1b[13;5u"] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        std::fs::write(
            workspace.path("send-hook.sh"),
            r#"input=$(cat)
printf '%s\n' "$input" >> send-prompts
case "$input" in
    *send-initial*)
        touch send-started
        sleep 8
        touch send-uninterrupted
        ;;
    *send-first*)
        test -f send-shell && touch send-shell-before-first
        ;;
esac
printf '%s\n' '{"decision":"block","reason":"Send hook finished."}'
"#,
        )
        .unwrap();
        let hooks = json!({
            "respondToBashCommands":false,
            "hooks":{"UserPromptSubmit":[{"hooks":[{
                "type":"command","command":"sh ./send-hook.sh"
            }]}]}
        })
        .to_string();
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        let queue_shell = format!("!touch send-shell{shortcut}");
        let send_draft = format!("send-second{shortcut}");
        let started = workspace.path("send-started");
        let mut steps = VecDeque::from([
            ("Working · /btw", queue_shell),
            ("Queued: !touch send-shell", "send-first\r".to_owned()),
            ("Queued: send-first", send_draft),
            ("! touch send-shell", String::new()),
            ("Send hook finished.", String::new()),
            ("Send hook finished.", String::new()),
            ("Enter send", "\x03\x03".to_owned()),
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
                "send-initial",
            ],
            true,
            move |screen| {
                if !started.is_file() {
                    return None;
                }
                let mut consumed = 0;
                while let Some((marker, _)) = steps.front() {
                    let Some(end) = terminal_prompt(&screen[consumed..], marker) else {
                        break;
                    };
                    consumed += end;
                    let (_, keys) = steps.pop_front().unwrap();
                    if !keys.is_empty() {
                        return Some((consumed, keys));
                    }
                }
                (consumed != 0).then_some((consumed, String::new()))
            },
        );
        let screen = text(&result).1;
        assert!(result.status.success(), "{screen}");
        assert!(workspace.path("send-started").is_file());
        assert!(!workspace.path("send-uninterrupted").exists(), "{screen}");
        assert!(
            workspace.path("send-shell-before-first").is_file(),
            "{screen}"
        );
        let prompts = std::fs::read_to_string(workspace.path("send-prompts"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["prompt"].clone())
            .collect::<Vec<_>>();
        assert_eq!(prompts, ["send-initial", "send-first", "send-second"]);
    }
}

#[test]
fn working_chat_escape_interrupts_without_replacing_the_unsent_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let hooks = hook_completing_during_edit(&workspace);
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let result = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            &hooks,
            "--",
            "interrupted prompt",
        ],
        &[
            ("Working · /btw", "my unsent draft"),
            ("my unsent draft", "\x1b"),
            ("prompt_check: the turn was stopped", ""),
            ("Enter send", "\x03\x03"),
        ],
        true,
    );
    let screen = text(&result).1;
    assert!(result.status.success(), "{screen}");
    let idle = screen
        .rsplit_once("prompt_check: the turn was stopped")
        .unwrap()
        .1;
    assert!(idle.contains("my unsent draft"), "{screen}");
    assert!(!workspace.path("hook-finished").exists(), "{screen}");
}

#[test]
fn working_chat_send_now_preserves_a_shell_that_moves_to_the_background() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let release = workspace.path("release");
    let result_file = workspace.path("bash-result");
    let reported_result = result_file.clone();
    let server = FakeAnthropic::answering(&["Follow-up reply while Bash is detached."]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let mut steps = VecDeque::from([
        (
            "Enter send",
            "!printf 'Bash-%s\\n' started; while [ ! -f release ]; do sleep .02; done; printf survived > bash-result\r",
        ),
        ("Bash-started", "follow-up now\x18\x13"),
        ("Bash running in background as ", ""),
        ("Follow-up reply while Bash is detached.", ""),
        ("(completed)", "/exit\r"),
    ]);
    let result = drive_terminal(
        command,
        &[
            "--model",
            "sonnet",
            "--settings",
            r#"{"respondToBashCommands":false}"#,
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            let end = if marker == "(completed)" {
                end + terminal_prompt(&screen[end..], "Enter send")?
            } else {
                end
            };
            steps.pop_front();
            if marker == "Follow-up reply while Bash is detached." {
                assert!(!reported_result.exists());
                std::fs::write(&release, "").unwrap();
            }
            Some((end, keys.into()))
        },
    );
    let screen = text(&result).1;
    assert!(result.status.success(), "{screen}");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]["messages"]
            .to_string()
            .contains("follow-up now")
    );
    assert_eq!(std::fs::read_to_string(result_file).unwrap(), "survived");
}
