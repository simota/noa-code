use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::os::unix::fs::DirBuilderExt;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn background_worker_fires_a_carried_loop_once_but_reports_a_missed_wakeup_on_restart() {
    use noa_code_agent::{Session, SessionConfig, SessionResume};
    use noa_code_core::{Block, Message, Role, StopReason};

    let id = "696e76d8-d8ca-4783-851f-594262c75750";
    let run = "d3d8342a-b96a-4cd0-b1ff-e525ad4e3320";
    let prompt = "Check the pending build";
    for handoff in [true, false] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let transcript = workspace.path("conversation.jsonl");
        let mut journal = Session::save(
            &transcript,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-opus-4-6".into(),
                effort: "medium".into(),
                permissions: "workspace-write".into(),
                compaction: true,
                system: "Test fixture".into(),
                agent: None,
            },
            &[
                Message {
                    role: Role::User,
                    blocks: vec![Block::Text("Start a loop".into())],
                },
                Message {
                    role: Role::Assistant,
                    blocks: vec![Block::Text("Loop scheduled".into())],
                },
            ],
            Some(&StopReason::EndTurn),
        )
        .unwrap()
        .into_journal();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let schedules = vec![json!({
            "wakeup": {
                "id":"a0b0c0d0","expires":now + 3600,"original":prompt,"iteration":2,"kept_alive":false,
            },
            "next":now - 1,
        })];
        if !handoff {
            journal.record_scheduled_tasks(schedules.clone()).unwrap();
        }
        drop(journal);
        let source = SessionResume::open(&transcript).unwrap();
        let identity = source.storage_identity().unwrap();
        drop(source);
        let job = state.path(&format!("noa-code/background-sessions/{id}"));
        let run_dir = job.join(format!("run-{run}"));
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&run_dir)
            .unwrap();
        std::fs::write(job.join("current"), run).unwrap();
        std::fs::write(job.join("job.json"), json!({
            "id":&id[..8],"sessionId":id,"kind":"background","transcript":transcript,"cwd":workspace.0,
        }).to_string()).unwrap();
        for name in ["lock", "input"] {
            std::fs::File::create(run_dir.join(name)).unwrap();
        }
        let command = || {
            let mut command = offline_command(&state, &workspace);
            command.env("TERM", "xterm");
            command
        };
        let mut worker = command();
        worker.args(["background-worker", id, run, "--source-identity", &identity]);
        if handoff {
            std::fs::write(
                run_dir.join("carried-schedules"),
                serde_json::to_vec(&schedules).unwrap(),
            )
            .unwrap();
        }
        let mut child = worker
            .args([
                "--",
                "--bg",
                "--resume",
                transcript.to_str().unwrap(),
                "--trust-project-instructions",
            ])
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(run_dir.join("output")).unwrap())
            .stderr(std::fs::File::create(run_dir.join("diagnostics")).unwrap())
            .spawn()
            .unwrap();
        let expected = if handoff {
            "Model request failed"
        } else {
            "wakeup passed while the background session was stopped"
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let observed = loop {
            let logs = command().args(["logs", id]).output().unwrap();
            let (stdout, stderr) = text(&logs);
            if stdout.contains(expected) {
                break stdout;
            }
            if Instant::now() >= deadline || child.try_wait().unwrap().is_some() {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{stdout}\n{stderr}");
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        assert_eq!(observed.matches(expected).count(), 1);
        if !handoff {
            let attached = terminal_sequence(
                command(),
                &["attach", id],
                &[("wakeup passed while the background", "/detach\r")],
            );
            assert!(attached.status.success(), "{}", text(&attached).1);
        }
        let stopped = command().args(["stop", id]).output().unwrap();
        assert!(stopped.status.success(), "{}", text(&stopped).1);
        child.wait().unwrap();
        let saved = Session::read(&transcript).unwrap();
        assert_eq!(
            saved
                .messages
                .iter()
                .filter(|message| message.has_user_input())
                .count(),
            if handoff { 2 } else { 1 }
        );
        assert!(saved.context.scheduled_tasks.is_empty());
        let usage = Session::read_usage_with_runs(&transcript).unwrap();
        assert_eq!(usage.scheduled_runs.len(), usize::from(handoff));
        assert_eq!(usage.scheduled_runs, saved.context.scheduled_runs);
        if handoff {
            let run = &usage.scheduled_runs[0];
            assert_eq!(run.prompt, prompt);
            assert_eq!(run.cadence, "Self-paced");
            assert!(usage.requests.is_empty());
        }
    }
}

#[test]
fn attached_escape_cancels_only_the_self_paced_loop_and_persists_the_cancellation() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "93401daa-9479-4977-8e85-55eda54619d0";
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let mut journal = Session::save(
        &transcript,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-opus-4-6".into(),
            effort: "medium".into(),
            permissions: "workspace-write".into(),
            compaction: true,
            system: "Test fixture".into(),
            agent: None,
        },
        &[Message {
            role: Role::User,
            blocks: vec![Block::Text("Start the checks".into())],
        }],
        Some(&StopReason::EndTurn),
    )
    .unwrap()
    .into_journal();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let cron = json!({
        "id":"10000000","cron":"0 9 * * *","prompt":"Send the reminder","next":now + 600,"expires":null,
    });
    let wakeup = json!({
        "wakeup":{"id":"10000001","expires":now + 3600,"original":"Check CI","iteration":1,"kept_alive":false},
        "next":now + 60,
    });
    let schedules = vec![cron.clone(), wakeup];
    journal.record_scheduled_tasks(schedules.clone()).unwrap();
    drop(journal);
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
        command
    };
    let launched = command()
        .args(["--bg", "--resume", id, "--trust-project-instructions"])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{}", text(&launched).1);
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let generation = std::fs::read_to_string(job.join("current")).unwrap();
    let run = job.join(format!("run-{generation}"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while std::fs::read_to_string(run.join("activity"))
        .as_deref()
        .ok()
        != Some("idle")
    {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            command().args(["logs", id]).output().unwrap()
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    let detached = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "draft"),
            ("draft", "\x1b"),
            ("noa-code> ", "\x03"),
            ("Press again to return to agents.", "\x03"),
            ("Background sessions", "\x1b"),
        ],
    );
    assert!(detached.status.success(), "{}", text(&detached).1);
    assert!(std::fs::read(run.join("input")).unwrap().is_empty());
    assert_eq!(
        Session::read(&transcript).unwrap().context.scheduled_tasks,
        schedules
    );

    let cancelled = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "\x1b"),
            ("Pending wakeup cancelled", "/detach\r"),
        ],
    );
    assert!(cancelled.status.success(), "{}", text(&cancelled).1);
    assert!(text(&cancelled).1.contains("Pending wakeup cancelled"));
    let saved = Session::read(&transcript).unwrap();
    assert_eq!(saved.context.scheduled_tasks, vec![cron.clone()]);
    assert_eq!(saved.messages.len(), 1);

    let restarted = command()
        .args(["respawn", id, "--trust-project-instructions"])
        .output()
        .unwrap();
    assert!(restarted.status.success(), "{}", text(&restarted).1);
    let output = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "/autocompact\r"),
            ("Auto-compact window", "/detach\r"),
        ],
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(
        Session::read(&transcript).unwrap().context.scheduled_tasks,
        vec![cron]
    );
}
