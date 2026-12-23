use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::Duration;

#[test]
fn local_peer_idle_subscription_notifies_the_watcher_without_a_turn_in_the_watched_session() {
    let workspace = Workspace::new();
    let watched = FakeAnthropic::answering(&[]);
    let notified = |request: &Value| {
        user_texts(request).iter().any(|text| {
            text.contains("<cross-session-message sender=\"worker\"")
                && text.contains("\nworker is idle.")
        })
    };
    let mut asked = false;
    let watcher = FakeAnthropic::serving_requests(
        3,
        move |request| {
            if !std::mem::replace(&mut asked, true) {
                tool_batch([(
                    "watch",
                    "SendMessage",
                    json!({"to":"worker","notify_when_idle":true}),
                )])
            } else if notified(request) {
                reply("Idle notification received.", "end_turn")
            } else {
                reply("Watching for idle.", "end_turn")
            }
        },
        || {},
    );
    let configure = |server: &FakeAnthropic| {
        let mut command = noa_code_command(Some(server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("ENABLE_TOOL_SEARCH", "false");
        command
    };
    let worker = configure(&watched);
    let (ready, waiting) = std::sync::mpsc::sync_channel(1);
    let (release, finish) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::spawn(move || {
        let mut ready = Some(ready);
        drive_terminal(
            worker,
            &[
                "--plain",
                "--model",
                "sonnet",
                "--name",
                "worker",
                "--trust-project-instructions",
            ],
            true,
            move |screen| {
                if let Some(signal) = ready.take() {
                    if let Some(prompt) = terminal_prompt(screen, "noa-code> ") {
                        signal.send(()).unwrap();
                        return Some((prompt, String::new()));
                    }
                    ready = Some(signal);
                    return None;
                }
                let notice = terminal_prompt(screen, "watcher requested an idle notification.")?;
                finish.recv_timeout(Duration::from_secs(10)).unwrap();
                Some((notice, "/exit\n".into()))
            },
        )
    });
    waiting.recv_timeout(Duration::from_secs(10)).unwrap();
    let output = drive_terminal(
        configure(&watcher),
        &[
            "--plain",
            "--model",
            "sonnet",
            "--name",
            "watcher",
            "--trust-project-instructions",
            "--allowedTools=SendMessage",
            "--",
            "Tell me when the worker is idle.",
        ],
        true,
        move |screen| {
            let done = terminal_prompt(screen, "Idle notification received.")?;
            let prompt = terminal_prompt(&screen[done..], "noa-code> ")?;
            release.send(()).unwrap();
            Some((done + prompt, "/exit\n".into()))
        },
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let output = worker.join().unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(watched.requests().is_empty());
    let requests = watcher.requests();
    assert!(matches!(requests.len(), 2 | 3), "{requests:?}");
    assert!(
        requests[1]
            .to_string()
            .contains("Requested an idle notification from worker.")
    );
    assert!(!notified(&requests[0]));
    assert!(notified(requests.last().unwrap()));
}

#[test]
fn local_peer_held_idle_notice_survives_resume_without_reaching_the_model() {
    let workspace = Workspace::new();
    let watched = FakeAnthropic::answering(&["Worker-only status."]);
    let watcher = FakeAnthropic::serving(vec![
        tool_batch([(
            "watch",
            "SendMessage",
            json!({"to":"worker","notify_when_idle":true}),
        )]),
        reply("Registered the watch.", "end_turn"),
    ]);
    let resumed = FakeAnthropic::answering(&["Independent turn finished."]);
    let configure = |server: &FakeAnthropic| {
        let mut command = noa_code_command(Some(server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("TERM", "xterm")
            .env("CLAUDE_CODE_NO_FLICKER", "0")
            .env("NOA_TEST_TERMINAL_COLUMNS", "120")
            .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN");
        command
    };
    let worker = configure(&watched)
        .args([
            "-p",
            "--model",
            "sonnet",
            "--name",
            "worker",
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
    let mut worker = PrintStream::attach(worker);
    worker.send(json!({
        "type":"user","message":{"role":"user","content":"Finish the worker turn."},
    }));
    assert_eq!(worker.until("result")["result"], "Worker-only status.");
    let id = "13d2f7c4-1c90-4118-9833-92a183f17170";
    let notice = "worker is idle. Last turn finished at";
    let original = terminal_sequence_with_stdout(
        configure(&watcher),
        &[
            "--model",
            "sonnet",
            "--name",
            "watcher",
            "--session-id",
            id,
            "--trust-project-instructions",
            "--allowedTools=SendMessage",
            "--settings",
            r#"{"crossSessionInbound":"hold"}"#,
            "Tell me when the worker is idle.",
        ],
        &[
            (notice, ""),
            ("Enter send", "\x0f"),
            ("Conversation ·", ""),
            (notice, "\x0f"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    worker.finish();
    assert!(original.status.success(), "{:?}", text(&original));
    assert_eq!(watcher.requests().len(), 2);
    assert!(!text(&original).1.contains("Worker-only status."));
    let reopened = terminal_sequence_with_stdout(
        configure(&resumed),
        &["--resume", id],
        &[
            ("Enter send", "\x0f"),
            ("Conversation ·", ""),
            (notice, "\x0f"),
            ("Enter send", "Continue normally.\r"),
            ("Independent turn finished.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    assert!(reopened.status.success(), "{:?}", text(&reopened));
    let requests = resumed.requests();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].to_string().contains(notice));
    assert!(!requests[0].to_string().contains("Worker-only status."));
}

#[test]
fn local_peer_idle_subscription_waits_for_an_attached_message_in_a_fresh_stream() {
    let workspace = Workspace::new();
    let (finish_work, work_can_finish) = std::sync::mpsc::sync_channel(1);
    let worker = FakeAnthropic::serving_requests(
        1,
        move |request| {
            assert!(
                user_texts(request)
                    .join("\n")
                    .contains("Process the attached work.")
            );
            work_can_finish
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
            reply(
                "Work finished.\nThe full log stays with the worker.",
                "end_turn",
            )
        },
        || {},
    );
    let watcher = FakeAnthropic::serving(vec![
        tool_batch([(
            "watch",
            "SendMessage",
            json!({"to":"worker","notify_when_idle":true,"message":"Process the attached work."}),
        )]),
        reply("Watching the worker.", "end_turn"),
        reply("Worker became idle.", "end_turn"),
    ]);
    let mut worker_stream = PrintStream::start_with(
        &workspace,
        &worker,
        &["--model", "sonnet", "--name", "worker"],
    );
    assert_eq!(
        worker_stream.control("worker", json!({"subtype":"initialize"}))["subtype"],
        "success"
    );
    let mut watcher_stream = PrintStream::start_with(
        &workspace,
        &watcher,
        &[
            "--model",
            "sonnet",
            "--name",
            "watcher",
            "--allowedTools=SendMessage",
        ],
    );
    watcher_stream.send(json!({
        "type":"user","message":{"role":"user","content":"Send the work and wait until the worker is idle."},
    }));
    assert_eq!(
        watcher_stream.until("result")["result"],
        "Watching the worker."
    );
    assert_eq!(watcher.requests().len(), 2);
    finish_work.send(()).unwrap();
    assert_eq!(
        worker_stream.until("result")["result"],
        "Work finished.\nThe full log stays with the worker."
    );
    assert_eq!(
        watcher_stream.until("result")["result"],
        "Worker became idle."
    );
    let requests = watcher.requests();
    assert_eq!(requests.len(), 3);
    let notice = user_texts(&requests[2]).join("\n");
    assert!(
        notice.contains("worker is idle. Last turn finished at "),
        "{notice}"
    );
    assert!(notice.contains(" UTC. Status: Work finished."), "{notice}");
    assert!(
        !notice.contains("The full log stays with the worker."),
        "{notice}"
    );
    watcher_stream.finish();
    worker_stream.finish();
}
