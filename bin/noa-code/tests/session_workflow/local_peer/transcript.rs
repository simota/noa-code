use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::renderer_fixtures::transcript_row;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::time::Duration;

#[test]
fn local_peer_transcript_shows_incoming_text_while_a_model_request_is_pending() {
    check_local_peer_transcript_while_working(false);
    check_local_peer_transcript_while_working(true);
}

fn check_local_peer_transcript_while_working(fullscreen: bool) {
    let workspace = Workspace::new();
    std::fs::write(workspace.path("peer-fixture.txt"), "The local tool result.").unwrap();
    let (release, resume) = std::sync::mpsc::sync_channel(1);
    let mut replies = [
        tool_batch([("read", "Read", json!({"file_path":"peer-fixture.txt"}))]),
        reply("The peer fixture turn finished.", "end_turn"),
    ]
    .into_iter()
    .enumerate();
    let receiver = FakeAnthropic::serving_requests(
        2,
        move |_| {
            let (index, answer) = replies.next().unwrap();
            if index == 0 {
                resume.recv_timeout(Duration::from_secs(20)).unwrap();
            }
            answer
        },
        || {},
    );
    let peer_text = format!(
        "The first line arrived.\nThis is the full second line. {}",
        "x".repeat(1050)
    );
    let sender = FakeAnthropic::serving(vec![
        tool_batch([(
            "send",
            "SendMessage",
            json!({"to":"receiver","message":peer_text}),
        )]),
        reply("The update was queued.", "end_turn"),
    ]);
    let config = workspace.path("config");
    let configure = |server: &FakeAnthropic| {
        let mut command = noa_code_command(Some(server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("TERM", "xterm")
            .env("NOA_TEST_TERMINAL_COLUMNS", "110");
        command
    };
    let mut send = configure(&sender);
    send.args([
        "-p",
        "--model",
        "sonnet",
        "--name",
        "sender",
        "--allowedTools=SendMessage",
        "Send the two-line update.",
    ]);

    let mut terminal = configure(&receiver);
    terminal
        .env("CLAUDE_CODE_NO_FLICKER", if fullscreen { "1" } else { "0" })
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN");
    let mut stage = 0;
    let output = drive_terminal(
        terminal,
        &[
            "--model",
            "sonnet",
            "--name",
            "receiver",
            "--allowedTools=Read",
            "--trust-project-instructions",
            "Read the fixture after the gate opens.",
        ],
        true,
        move |screen| {
            let (end, keys) = match stage {
                0 => (terminal_prompt(screen, "Working · /btw")?, "\x0f"),
                1 => {
                    let end = terminal_prompt(screen, "Ctrl+O back")?;
                    let output = send.output().unwrap();
                    assert!(output.status.success(), "{:?}", text(&output));
                    (end, "")
                }
                2 => {
                    let heading = terminal_prompt(screen, "Waiting to be delivered")?;
                    let sender =
                        heading + terminal_prompt(&screen[heading..], "Message from sender")?;
                    let body = sender
                        + terminal_prompt(&screen[sender..], "This is the full second line.")?;
                    release.send(()).unwrap();
                    (body, "")
                }
                3 => {
                    let ready = terminal_prompt(screen, "The peer fixture turn finished.")?;
                    let end = ready + terminal_prompt(&screen[ready..], "Ctrl+O back")?;
                    let view = String::from_utf8_lossy(&screen[..end]);
                    let (_, latest) = view.rsplit_once("Conversation ·")?;
                    assert!(!latest.contains("Waiting to be delivered"), "{latest}");
                    assert!(latest.contains("Message from sender"), "{latest}");
                    assert!(latest.contains("This is the full second line."), "{latest}");
                    (end, "\x0f")
                }
                4 => (terminal_prompt(screen, "Enter send")?, "/exit\r"),
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        },
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = receiver.requests();
    assert_eq!(requests.len(), 2);
    assert!(!user_texts(&requests[0]).join("\n").contains(&peer_text));
    let delivered = user_texts(&requests[1]).join("\n");
    assert_eq!(delivered.matches(&peer_text).count(), 1);
}

#[test]
fn local_peer_attached_transcript_moves_waiting_messages_into_live_history() {
    let workspace = Workspace::new();
    let (request_started, started) = std::sync::mpsc::sync_channel(1);
    let (release, resume) = std::sync::mpsc::sync_channel(1);
    let mut replies = [
        reply("The first model request finished.", "end_turn"),
        reply("Delivered peer update read.", "end_turn"),
    ]
    .into_iter()
    .enumerate();
    let receiver = FakeAnthropic::serving_requests(
        2,
        move |_| {
            let (index, reply) = replies.next().unwrap();
            if index == 0 {
                request_started.send(()).unwrap();
                resume.recv_timeout(Duration::from_secs(20)).unwrap();
            }
            reply
        },
        || {},
    );
    let peer_text = format!(
        "Queued background update.\nFull text while the worker is busy. {}",
        "x".repeat(1040)
    );
    let sender = FakeAnthropic::serving(vec![
        tool_batch([(
            "send",
            "SendMessage",
            json!({"to":"receiver","message":peer_text}),
        )]),
        reply("The queued update was sent.", "end_turn"),
    ]);
    let configure = |server: &FakeAnthropic| {
        let mut command = noa_code_command(Some(server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("TERM", "xterm")
            .env("NOA_TEST_TERMINAL_COLUMNS", "120");
        command
    };
    let launched = configure(&receiver)
        .args([
            "--bg",
            "--model",
            "sonnet",
            "--name",
            "receiver",
            "--trust-project-instructions",
            "--settings",
            r#"{"crossSessionInbound":"accept"}"#,
            "Run a request before the incoming update.",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{:?}", text(&launched));
    let report = text(&launched).0;
    let id = report.split_whitespace().last().unwrap();
    let mut send = configure(&sender);
    let attached = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        let mut stage = 0;
        drive_terminal(configure(&receiver), &["attach", id], true, move |screen| {
            let (end, keys) = match stage {
                0 => (terminal_prompt(screen, "Ctrl+O transcript")?, "\x0f"),
                1 => {
                    let end = terminal_prompt(screen, "Ctrl+O back")?;
                    let output = send
                        .args([
                            "-p",
                            "--model",
                            "sonnet",
                            "--name",
                            "sender",
                            "--allowedTools=SendMessage",
                            "Send the pending update.",
                        ])
                        .output()
                        .unwrap();
                    assert!(output.status.success(), "{:?}", text(&output));
                    (end, "")
                }
                2 => {
                    let pending = terminal_prompt(screen, "Waiting to be delivered")?;
                    let sender =
                        pending + terminal_prompt(&screen[pending..], "Message from sender")?;
                    let body = sender
                        + terminal_prompt(
                            &screen[sender..],
                            "Full text while the worker is busy.",
                        )?;
                    release.send(()).unwrap();
                    (body, "")
                }
                3 => {
                    let end = terminal_prompt(screen, "Delivered peer update read.")?;
                    let output = String::from_utf8_lossy(&screen[..end]);
                    let (_, frame) = output.rsplit_once("Conversation ·")?;
                    assert!(!frame.contains("Waiting to be delivered"), "{frame}");
                    assert!(frame.contains("Message from sender"), "{frame}");
                    assert!(
                        frame.contains("Full text while the worker is busy."),
                        "{frame}"
                    );
                    (end, "\x0f")
                }
                4 => (terminal_prompt(screen, "noa-code> ")?, "\x1a"),
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        })
    }));
    let stopped = configure(&receiver).args(["stop", id]).output().unwrap();
    let attached = attached.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    assert!(attached.status.success(), "{:?}", text(&attached));
    assert!(stopped.status.success(), "{:?}", text(&stopped));
    let requests = receiver.requests();
    assert_eq!(requests.len(), 2);
    assert!(!user_texts(&requests[0]).join("\n").contains(&peer_text));
    assert_eq!(
        user_texts(&requests[1])
            .join("\n")
            .matches(&peer_text)
            .count(),
        1
    );
}

#[test]
fn local_peer_attached_preview_expands_and_verbose_reattach_shows_the_entire_message() {
    let workspace = Workspace::new();
    let peer_text = "First line from the attached peer.\nFull text from the attached peer.";
    let receiver = FakeAnthropic::answering(&["Worker is ready.", "Peer receipt recorded."]);
    let sender = FakeAnthropic::serving(vec![
        tool_batch([(
            "send",
            "SendMessage",
            json!({"to":"receiver","message":peer_text}),
        )]),
        reply("The update was sent.", "end_turn"),
    ]);
    let configure = |server: &FakeAnthropic| {
        let mut command = noa_code_command(Some(server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("TERM", "xterm")
            .env("NOA_TEST_TERMINAL_COLUMNS", "110")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
        command
    };
    let launched = configure(&receiver)
        .args([
            "--bg",
            "--model",
            "sonnet",
            "--name",
            "receiver",
            "--trust-project-instructions",
            "--settings",
            r#"{"crossSessionInbound":"accept"}"#,
            "Start the worker.",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{:?}", text(&launched));
    let report = text(&launched).0;
    let id = report.split_whitespace().last().unwrap();
    let mut send = configure(&sender);
    let attached = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut stage = 0;
        let attached = drive_terminal(configure(&receiver), &["attach", id], true, move |screen| {
            let (end, keys) = match stage {
                0 => {
                    let end = terminal_prompt(screen, "Worker is ready.")?;
                    let output = send
                        .args([
                            "-p",
                            "--model",
                            "sonnet",
                            "--name",
                            "sender",
                            "--allowedTools=SendMessage",
                            "Send the attached status.",
                        ])
                        .output()
                        .unwrap();
                    assert!(output.status.success(), "{:?}", text(&output));
                    (end, String::new())
                }
                1 => {
                    let end = terminal_prompt(screen, "Peer receipt recorded.")?;
                    let preview = "Message from sender: First line from the attached peer.…";
                    let frame = String::from_utf8_lossy(&screen[..end]);
                    assert!(
                        !frame.contains("Full text from the attached peer."),
                        "{frame}"
                    );
                    let row = transcript_row(&screen[..end], preview).expect("attached preview");
                    (end, format!("\x1b[<0;10;{row}M\x1b[<0;10;{row}m"))
                }
                2 => (
                    terminal_prompt(screen, "Full text from the attached peer.")?,
                    "\x0f".into(),
                ),
                3 => {
                    let header = terminal_prompt(screen, "Conversation ·")?;
                    let body = header
                        + terminal_prompt(&screen[header..], "Full text from the attached peer.")?;
                    (body, "\x0f".into())
                }
                4 => (terminal_prompt(screen, "noa-code> ")?, "\x1a".into()),
                _ => return None,
            };
            stage += 1;
            Some((end, keys))
        });
        assert!(attached.status.success(), "{:?}", text(&attached));
        let verbose = terminal_sequence_with_stdout(
            configure(&receiver),
            &["attach", id, "--verbose"],
            &[("Full text from the attached peer.", "\x1a")],
            true,
        );
        assert!(verbose.status.success(), "{:?}", text(&verbose));
        let screen = text(&verbose).1;
        assert!(
            screen.contains("First line from the attached peer."),
            "{screen}"
        );
        assert!(
            !screen.contains("First line from the attached peer.…"),
            "{screen}"
        );
    }));
    let stopped = configure(&receiver).args(["stop", id]).output().unwrap();
    attached.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    assert!(stopped.status.success(), "{:?}", text(&stopped));
    let requests = receiver.requests();
    assert_eq!(requests.len(), 2);
    assert!(user_texts(&requests[1]).join("\n").contains(peer_text));
}

#[test]
fn local_peer_preview_can_be_expanded_or_shown_in_full_with_verbose() {
    for (fullscreen, verbose) in [(false, false), (false, true), (true, false), (true, true)] {
        check_local_peer_preview(fullscreen, verbose);
    }
}

fn check_local_peer_preview(fullscreen: bool, verbose: bool) {
    let workspace = Workspace::new();
    let peer_text = "First line of the update.\nFull text from the peer.";
    let receiver = FakeAnthropic::serving(vec![reply("Peer fixture received.", "end_turn")]);
    let sender = FakeAnthropic::serving(vec![
        tool_batch([(
            "send",
            "SendMessage",
            json!({"to":"receiver","message":peer_text}),
        )]),
        reply("The update was queued.", "end_turn"),
    ]);
    let config = workspace.path("config");
    let configure = |server: &FakeAnthropic| {
        let mut command = noa_code_command(Some(server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ENABLE_TOOL_SEARCH", "false");
        command
    };
    let mut send = configure(&sender);
    send.args([
        "-p",
        "--name",
        "sender",
        "--allowedTools=SendMessage",
        "Send the two-line update.",
    ]);
    let mut terminal = configure(&receiver);
    terminal
        .env("TERM", "xterm")
        .env("CLAUDE_CODE_NO_FLICKER", if fullscreen { "1" } else { "0" })
        .env("NOA_TEST_TERMINAL_COLUMNS", "90")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
    let mut args = vec!["--name", "receiver", "--trust-project-instructions"];
    if verbose {
        args.push("--verbose");
    }
    let mut stage = 0;
    let output = drive_terminal(terminal, &args, true, move |screen| {
        let (end, keys) = match stage {
            0 => {
                let end = terminal_prompt(screen, "Enter send")?;
                let output = send.output().unwrap();
                assert!(output.status.success(), "{:?}", text(&output));
                (end, String::new())
            }
            1 => {
                let ready = terminal_prompt(screen, "Peer fixture received.")?;
                let end = ready + terminal_prompt(&screen[ready..], "Enter send")?;
                let frame = String::from_utf8_lossy(&screen[..end]);
                let preview = "Message from sender: First line of the update.…";
                assert_eq!(
                    frame.contains("Full text from the peer."),
                    verbose,
                    "{frame}"
                );
                assert_eq!(frame.contains(preview), !verbose, "{frame}");
                if fullscreen && !verbose {
                    let row = transcript_row(&screen[..end], preview).unwrap();
                    (end, format!("\x1b[<0;22;{row}M\x1b[<0;22;{row}m"))
                } else {
                    (end, "/exit\r".into())
                }
            }
            2 if fullscreen && !verbose => {
                let body = terminal_prompt(screen, "Full text from the peer.")?;
                (body, "/exit\r".into())
            }
            _ => return None,
        };
        stage += 1;
        Some((end, keys))
    });
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = receiver.requests();
    assert_eq!(requests.len(), 1);
    assert!(user_texts(&requests[0]).join("\n").contains(peer_text));
}
