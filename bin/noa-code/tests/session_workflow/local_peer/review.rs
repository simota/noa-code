use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::os::unix::fs::OpenOptionsExt;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn local_peer_background_review_begins_when_the_terminal_attaches() {
    let workspace = Workspace::new();
    let receiver =
        FakeAnthropic::answering(&["Peer worker idle.", "Approved background update read."]);
    let sender = FakeAnthropic::serving(
        ["Discard", "Expire", "Keep"]
            .into_iter()
            .map(|action| {
                tool_batch([(
                    action,
                    "SendMessage",
                    json!({"to":"receiver","message":format!("{action} this background update.")}),
                )])
            })
            .chain([reply("The background messages were offered.", "end_turn")])
            .collect(),
    );
    let configure = |server: &FakeAnthropic| {
        let mut command = noa_code_command(Some(server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("TERM", "xterm");
        command
    };
    let launched = configure(&receiver)
        .args([
            "--bg",
            "--name",
            "receiver",
            "--model",
            "sonnet",
            "--trust-project-instructions",
            "--settings",
            r#"{"env":{"CLAUDE_CODE_USER_DIALOG_TIMEOUT_MS":"1700"}}"#,
            "Start the background receiver.",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{:?}", text(&launched));
    let report = text(&launched).0;
    let id = report.split_whitespace().last().unwrap();
    let attached = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let until = Instant::now() + Duration::from_secs(5);
        while receiver.requests().is_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(receiver.requests().len(), 1);
        let offered = configure(&sender)
            .args([
                "-p",
                "--name",
                "sender",
                "--model",
                "sonnet",
                "--permission-mode",
                "bypassPermissions",
                "--allowedTools=SendMessage",
                "Send the three updates.",
            ])
            .output()
            .unwrap();
        assert!(offered.status.success(), "{:?}", text(&offered));
        for request in &sender.requests()[1..] {
            assert!(request.to_string().contains("Message held by receiver"));
        }
        std::thread::sleep(Duration::from_millis(1800));
        assert_eq!(receiver.requests().len(), 1);
        let first_attachment = terminal_sequence(
            configure(&receiver),
            &["attach", id],
            &[(
                "Message from sender: Discard this background update.",
                "\x1a",
            )],
        );
        assert!(
            first_attachment.status.success(),
            "{:?}",
            text(&first_attachment)
        );
        std::thread::sleep(Duration::from_millis(1800));
        assert_eq!(receiver.requests().len(), 1);
        terminal_sequence(
            configure(&receiver),
            &["attach", id],
            &[
                (
                    "Message from sender: Discard this background update.",
                    "\x1b",
                ),
                ("Message from sender: Expire this background update.", ""),
                ("Peer message expired.", ""),
                ("Message from sender: Keep this background update.", "y\r"),
                ("Approved background update read.", "\x1a"),
            ],
        )
    }));
    let stopped = configure(&receiver).args(["stop", id]).output().unwrap();
    let attached = attached.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    assert!(attached.status.success(), "{:?}", text(&attached));
    assert!(stopped.status.success(), "{:?}", text(&stopped));
    let requests = receiver.requests();
    assert_eq!(requests.len(), 2);
    let input = user_texts(&requests[1]).join("\n");
    assert!(input.contains("Keep this background update."), "{input}");
    assert!(
        !input.contains("Discard this background update."),
        "{input}"
    );
    assert!(!input.contains("Expire this background update."), "{input}");
}

#[test]
fn local_peer_background_review_waits_for_an_earlier_permission_dialog() {
    let workspace = Workspace::new();
    let receiver = FakeAnthropic::serving(vec![
        tool_batch([(
            "write-approval",
            "write",
            json!({"path":"approved.txt","content":"Approved."}),
        )]),
        reply("The tool was handled.", "end_turn"),
        reply("The peer update was handled.", "end_turn"),
    ]);
    let sender = FakeAnthropic::serving(vec![
        tool_batch([(
            "peer-update",
            "SendMessage",
            json!({"to":"receiver","message":"This should survive a queued dialog."}),
        )]),
        reply("Offered the update.", "end_turn"),
    ]);
    let configure = |server: &FakeAnthropic| {
        let mut command = noa_code_command(Some(server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("TERM", "xterm")
            .env("NO_COLOR", "1")
            .env("CLAUDE_AX_SCREEN_READER", "0")
            .env("NOA_TEST_TERMINAL_COLUMNS", "120")
            .env("CLAUDE_CODE_DISABLE_MOUSE_CLICKS", "1");
        command
    };
    let launched = configure(&receiver)
        .args([
            "--bg",
            "--name",
            "receiver",
            "--model",
            "sonnet",
            "--trust-project-instructions",
            "--settings",
            r#"{"permissions":{"ask":["Write(./approved.txt)"]},"env":{"CLAUDE_CODE_USER_DIALOG_TIMEOUT_MS":"1700"}}"#,
            "Write after approval.",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{:?}", text(&launched));
    let report = text(&launched).0;
    let id = report.split_whitespace().last().unwrap();
    let job = std::fs::read_dir(workspace.path("noa-code/background-sessions"))
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| entry.path().join("current").is_file())
        .unwrap()
        .path();
    let generation = std::fs::read_to_string(job.join("current")).unwrap();
    let output = job
        .join(format!("run-{}", generation.trim()))
        .join("output");
    let mut send = configure(&sender);
    let attached = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut offered = false;
        let mut approved = false;
        drive_terminal(
            configure(&receiver),
            &["attach", id],
            false,
            move |screen| {
                if !offered {
                    let tool = terminal_prompt(screen, "nothing chosen")?;
                    let sender = send
                        .args([
                            "-p",
                            "--name",
                            "sender",
                            "--model",
                            "sonnet",
                            "--permission-mode",
                            "bypassPermissions",
                            "--allowedTools=SendMessage",
                            "Offer the update.",
                        ])
                        .output()
                        .unwrap();
                    assert!(sender.status.success(), "{:?}", text(&sender));
                    let deadline = Instant::now() + Duration::from_secs(4);
                    loop {
                        let events = std::fs::read_to_string(&output).unwrap();
                        if events.contains("noa_review_peer_message") {
                            break;
                        }
                        assert!(
                            Instant::now() < deadline,
                            "The peer review was never queued"
                        );
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    std::thread::sleep(Duration::from_millis(1900));
                    let events = std::fs::read_to_string(&output).unwrap();
                    assert!(
                        !events.contains("Peer message expired."),
                        "The queued review expired before it was shown"
                    );
                    offered = true;
                    return Some((tool, "\t\r".into()));
                }
                if !approved {
                    let peer = terminal_prompt(screen, "This should survive a queued dialog.")?;
                    let tool = terminal_prompt(screen, "The tool was handled.")?;
                    approved = true;
                    return Some((peer.max(tool), "y\r".into()));
                }
                terminal_prompt(screen, "The peer update was handled.")
                    .map(|peer| (peer, "\x1a".into()))
            },
        )
    }));
    let stopped = configure(&receiver).args(["stop", id]).output().unwrap();
    let attached = attached.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    assert!(attached.status.success(), "{:?}", text(&attached));
    assert!(stopped.status.success(), "{:?}", text(&stopped));
    assert_eq!(
        std::fs::read_to_string(workspace.path("approved.txt")).unwrap(),
        "Approved."
    );
    let requests = receiver.requests();
    assert_eq!(requests.len(), 3);
    let input = user_texts(&requests[2]).join("\n");
    assert!(
        input.contains("This should survive a queued dialog."),
        "{input}"
    );
}

#[test]
fn local_peer_config_releases_held_messages_in_the_same_session() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let settings = config.join("settings.json");
    std::fs::write(&settings, r#"{"crossSessionInbound":"hold"}"#).unwrap();
    let receiver = FakeAnthropic::answering(&["Released peer message handled."]);
    let sender = FakeAnthropic::serving(vec![
        tool_batch([(
            "send",
            "SendMessage",
            json!({"to":"receiver","message":"Release this queued update."}),
        )]),
        reply("Message sent.", "end_turn"),
    ]);
    let configure = |server: &FakeAnthropic| {
        let mut command = noa_code_command(Some(server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("ENABLE_TOOL_SEARCH", "false");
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
        "Send the queued update.",
    ]);
    let mut entered = false;
    let mut steps = VecDeque::from([
        ("held by this session's inbound policy.", ""),
        ("Enter send", "/config\r"),
        (
            "Settings · Enter selects · Esc closes",
            "\x1b[A\x1b[A\x1b[A\x1b[A\x1b[A",
        ),
        ("> Messages from your other sessions      hold", "\r"),
        ("> hold", "\x1b[A\r"),
        ("Set Messages from your other sessions to accept", ""),
        ("Released peer message handled.", ""),
        ("Enter send", "/exit\r"),
    ]);
    let output = drive_terminal(
        configure(&receiver),
        &[
            "--model",
            "sonnet",
            "--name",
            "receiver",
            "--trust-project-instructions",
        ],
        true,
        move |screen| {
            if !entered {
                let prompt = terminal_prompt(screen, "Enter send")?;
                let result = send.output().unwrap();
                assert!(result.status.success(), "{:?}", text(&result));
                entered = true;
                return Some((prompt, String::new()));
            }
            let mut consumed = 0;
            while let Some((end, reply)) = steps.front().and_then(|&(prompt, reply)| {
                terminal_prompt(&screen[consumed..], prompt).map(|end| (end, reply))
            }) {
                consumed += end;
                steps.pop_front();
                if !reply.is_empty() {
                    return Some((consumed, reply.into()));
                }
            }
            (consumed != 0).then_some((consumed, String::new()))
        },
    );
    assert!(output.status.success(), "{:?}", text(&output));
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(settings).unwrap()).unwrap(),
        json!({"crossSessionInbound":"accept"})
    );
    assert!(
        sender.requests()[1]
            .to_string()
            .contains("Message held by receiver")
    );
    let requests = receiver.requests();
    assert_eq!(requests.len(), 1);
    let input = user_texts(&requests[0]).join("\n");
    assert!(input.contains("Release this queued update."), "{input}");
}

#[test]
fn local_peer_releases_a_full_hold_queue_over_two_model_requests() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let settings = config.join("settings.json");
    std::fs::write(&settings, r#"{"crossSessionInbound":"hold"}"#).unwrap();
    let server = FakeAnthropic::answering(&["First batch read.", "Second batch read."]);
    let child = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--name",
            "receiver",
            "--model",
            "sonnet",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stream = PrintStream::attach(child);
    assert_eq!(
        stream.control("ready", json!({"subtype":"initialize"}))["subtype"],
        "success"
    );

    let registry = std::fs::read_dir(workspace.path("noa-code"))
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| entry.file_name().to_string_lossy().starts_with("peers-"))
        .unwrap()
        .path();
    let receiver = std::fs::read_dir(registry)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let messages: Vec<_> = (0..100)
        .map(|number| json!({"sender":"fixture", "text":format!("Pending message {number}.")}))
        .collect();
    let staged = receiver.join("staged-inbox");
    let file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&staged)
        .unwrap();
    serde_json::to_writer(file, &json!({"messages":messages})).unwrap();
    std::fs::rename(staged, receiver.join("inbox.json")).unwrap();

    let updated = config.join("updated-settings");
    std::fs::write(&updated, r#"{"crossSessionInbound":"accept"}"#).unwrap();
    std::fs::rename(updated, settings).unwrap();
    assert_eq!(stream.until("result")["result"], "First batch read.");
    let reads = server.requests();
    let initial = user_texts(&reads[0]).join("\n");
    assert_eq!(
        initial
            .matches("<cross-session-message sender=\"fixture\"")
            .count(),
        50
    );
    assert!(initial.contains("Pending message 49."));
    assert!(!initial.contains("Pending message 50."));
    assert_eq!(stream.until("result")["result"], "Second batch read.");
    let reads = server.requests();
    let complete = user_texts(&reads[1]).join("\n");
    assert_eq!(
        complete
            .matches("<cross-session-message sender=\"fixture\"")
            .count(),
        100
    );
    assert!(complete.contains("Pending message 99."));
    stream.finish();
}
