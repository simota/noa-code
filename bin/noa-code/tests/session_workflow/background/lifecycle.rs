use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};
use std::io::Write;
use std::time::{Duration, Instant};

#[test]
fn agents_view_and_attach_restart_the_same_stopped_background_conversation() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "95193d7b-9f7a-42b0-8dc8-104ba8b2c200";
    std::fs::write(
        state.path(".claude.json"),
        json!({"projects":{
            workspace.0.to_str().unwrap(): {"hasTrustDialogAccepted":true}
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        json!({"hooks":{"SessionStart":[{"matcher":"resume","hooks":[{
            "type":"command","command":"touch resumed-hook"
        }]}]}})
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
    let status = || {
        let output = command()
            .args(["agents", "--json", "--all"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["sessionId"], id);
        rows.into_iter().next().unwrap()
    };
    let stop = || {
        let output = command().args(["stop", id]).output().unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        assert_eq!(status()["state"], "stopped");
    };
    let launched = command()
        .args([
            "--bg",
            "--safe-mode",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--name",
            "Restorable worker",
            "/color red",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{}", text(&launched).1);
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let current = state.path(&format!("noa-code/background-sessions/{id}/current"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !noa_code_agent::Session::read(&transcript)
        .is_ok_and(|saved| saved.context.color.as_deref() == Some("red"))
    {
        assert!(Instant::now() < deadline, "worker did not save the color");
        std::thread::sleep(Duration::from_millis(20));
    }
    let original = std::fs::read(&transcript).unwrap();
    let generation = std::fs::read_to_string(&current).unwrap();
    stop();
    let output = terminal_sequence_with_stdout(
        command(),
        &["attach", id],
        &[("noa-code> ", "/exit\r"), ("New task › ", "\x1b")],
        true,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(status()["state"], "working", "{}", text(&output).1);
    assert_ne!(std::fs::read_to_string(&current).unwrap(), generation);
    stop();

    let output = terminal_sequence(
        command(),
        &["agents", "--trust-project-instructions"],
        &[
            ("New task › ", "\x1b[B\r"),
            ("noa-code> ", "/color blue\r"),
            ("Session color set to: blue", "/exit\r"),
            ("New task › ", "\x1b"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(status()["state"], "working", "{}", text(&output).1);
    let restarted = std::fs::read_to_string(&current).unwrap();
    assert_ne!(restarted, generation);
    assert!(std::fs::read(&transcript).unwrap().starts_with(&original));
    stop();

    let open = noa_code_agent::SessionResume::open(&transcript).unwrap();
    let output = terminal_sequence(command(), &["attach", id], &[]);
    assert!(!output.status.success());
    assert!(
        text(&output)
            .1
            .contains("This conversation is already open")
    );
    assert_eq!(std::fs::read_to_string(&current).unwrap(), restarted);
    assert_eq!(status()["state"], "stopped");
    drop(open);

    let config = state.path(".claude.json");
    let trusted = std::fs::read(&config).unwrap();
    std::fs::remove_file(&config).unwrap();
    let output = terminal_sequence(
        command(),
        &["attach", id],
        &[("for this background session? [y/N] ", "n\n")],
    );
    assert!(!output.status.success());
    assert!(text(&output).1.contains("Workspace not trusted"));
    assert_eq!(std::fs::read_to_string(&current).unwrap(), restarted);
    assert_eq!(status()["state"], "stopped");
    std::fs::write(config, trusted).unwrap();

    let output = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "/color green\r"),
            ("Session color set to: green", "\x1a"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(status()["state"], "working");
    assert_ne!(std::fs::read_to_string(&current).unwrap(), restarted);
    assert!(std::fs::read(&transcript).unwrap().starts_with(&original));
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    assert_eq!(saved.context.color.as_deref(), Some("green"));
    assert_eq!(saved.name.as_deref(), Some("Restorable worker"));
    assert_eq!(saved.config.cwd, workspace.0);
    stop();
    assert!(!workspace.path("resumed-hook").exists());
}

#[test]
fn agents_view_confirms_fresh_restart_for_a_session_without_saved_history() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "1ca1d68f-7edf-44f4-b7f3-45bc25eaeb4e";
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let current = job.join("current");
    let launch = command()
        .args([
            "--bg",
            "--safe-mode",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--name",
            "Early session",
        ])
        .output()
        .unwrap();
    assert!(launch.status.success(), "{}", text(&launch).1);
    let generation = std::fs::read_to_string(&current).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let rows = command().args(["agents", "--json"]).output().unwrap();
        let rows: Vec<Value> = serde_json::from_slice(&rows.stdout).unwrap();
        if rows.iter().any(|row| row["status"] == "idle") {
            break;
        }
        assert!(Instant::now() < deadline, "{rows:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let stop = || {
        let output = command().args(["stop", id]).output().unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
    };
    stop();
    assert!(!transcript.exists());
    let output = terminal_sequence(command(), &["attach", id], &[]);
    assert!(!output.status.success());
    assert!(
        text(&output)
            .1
            .contains("This session has no saved transcript.")
    );
    assert_eq!(std::fs::read_to_string(&current).unwrap(), generation);

    let notice = "Press Enter again to restart this session fresh";
    let agents = |steps: &[(&str, &str)]| {
        terminal_sequence(
            command(),
            &["agents", "--trust-project-instructions"],
            steps,
        )
    };
    let canceled = agents(&[
        ("New task › ", "\x1b[B"),
        ("›   Stopped", "\r"),
        (notice, "\x1b"),
        ("Restart canceled.", "\r"),
        (notice, "\x1b"),
        ("Restart canceled.", "/exit\r"),
    ]);
    assert!(canceled.status.success(), "{}", text(&canceled).1);
    assert_eq!(std::fs::read_to_string(&current).unwrap(), generation);
    assert!(!transcript.exists());

    let storage = transcript.parent().unwrap();
    std::fs::create_dir_all(storage).unwrap();
    std::os::unix::fs::symlink("missing-transcript", &transcript).unwrap();
    let rejected = agents(&[
        ("New task › ", "\x1b[B"),
        ("›   Stopped", "\r"),
        (
            "Session storage already exists without a readable transcript.",
            "\x1b",
        ),
    ]);
    assert!(rejected.status.success(), "{}", text(&rejected).1);
    assert!(!text(&rejected).1.contains(notice));
    assert_eq!(std::fs::read_to_string(&current).unwrap(), generation);
    assert!(std::fs::symlink_metadata(&transcript).unwrap().is_symlink());
    std::fs::remove_file(&transcript).unwrap();
    std::fs::remove_dir(storage).unwrap();

    let output = agents(&[
        ("New task › ", "\x1b[B"),
        ("›   Stopped", "\r"),
        (notice, "\r"),
        ("noa-code> ", "/color blue\r"),
        ("Session color set to: blue", "\x1a"),
        ("New task › ", "/exit\r"),
    ]);
    assert!(output.status.success(), "{}", text(&output).1);
    let restarted = std::fs::read_to_string(&current).unwrap();
    assert_ne!(generation, restarted);
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    assert_eq!(saved.name.as_deref(), Some("Early session"));
    assert_eq!(saved.config.cwd, workspace.0);
    assert_eq!(saved.context.color.as_deref(), Some("blue"));
    assert!(saved.messages.is_empty());
    let mode: Value = serde_json::from_slice(
        &std::fs::read(job.join(format!("run-{restarted}/launch-restrictions.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(mode["safe"], true);
    stop();
}

#[test]
fn background_idleness_preserves_pinned_and_queued_work_then_retires_cleanly() {
    use std::io::Write;

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "cabeec51-6fea-4ed3-93ab-808eb587c058";
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    std::fs::write(
        state.path(".claude.json"),
        json!({"projects":{
            workspace.0.to_str().unwrap(): {"hasTrustDialogAccepted":true}
        }})
        .to_string(),
    )
    .unwrap();
    let launched = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "/color red",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{}", text(&launched).1);
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let generation = std::fs::read_to_string(job.join("current")).unwrap();
    let run = job.join(format!("run-{generation}"));
    let wait = |condition: &mut dyn FnMut() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "{}",
                std::fs::read_to_string(run.join("output")).unwrap()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let color = |expected: &str| {
        noa_code_agent::Session::read(&transcript)
            .is_ok_and(|saved| saved.context.color.as_deref() == Some(expected))
    };
    wait(&mut || color("red"));
    let original = std::fs::read(&transcript).unwrap();
    let probe = |id, next: Option<&str>| {
        let input = std::fs::OpenOptions::new()
            .append(true)
            .open(run.join("input"))
            .unwrap();
        let mut input = FileLock::exclusive(input).unwrap();
        writeln!(
            input,
            "{}",
            json!({"type":"control_request","request_id":id,"request":{"subtype":"retire_idle_worker"}}),
        )
        .unwrap();
        if let Some(next) = next {
            writeln!(
                input,
                "{}",
                json!({"type":"user","message":{"role":"user","content":next}}),
            )
            .unwrap();
        }
    };
    let answer = |id: &str, expected: bool| {
        wait(&mut || {
            std::fs::read_to_string(run.join("output"))
                .unwrap()
                .lines()
                .any(|line| {
                    serde_json::from_str::<Value>(line).is_ok_and(|frame| {
                        frame["response"]["request_id"] == id
                            && frame["response"]["response"]["retiring"] == expected
                    })
                })
        });
    };
    probe("queued-behind-probe", Some("/color green"));
    answer("queued-behind-probe", false);
    wait(&mut || color("green"));
    std::fs::File::create(job.join("pinned")).unwrap();
    probe("pinned-probe", None);
    answer("pinned-probe", false);
    std::fs::remove_file(job.join("pinned")).unwrap();
    let approval = run.join("approval-test");
    std::fs::write(&approval, r#"{"tool_name":"AskUserQuestion","input":{}}"#).unwrap();
    probe("approval-probe", None);
    answer("approval-probe", false);
    std::fs::remove_file(approval).unwrap();
    probe("idle-probe", None);
    answer("idle-probe", true);
    wait(&mut || {
        std::fs::read_to_string(run.join("exit")).is_ok_and(|state| state.trim() == "done")
    });

    let output = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "/color blue\r"),
            ("Session color set to: blue", "\x1a"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert_ne!(
        std::fs::read_to_string(job.join("current")).unwrap(),
        generation
    );
    assert!(color("blue"));
    assert!(std::fs::read(&transcript).unwrap().starts_with(&original));
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}

#[test]
fn background_idle_resume_keeps_zip_plugins_until_stopped() {
    use zip::{ZipWriter, write::SimpleFileOptions};

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "db2aff4e-bab7-4db8-96c9-e866f5e014d9";
    let archive_path = workspace.path("idle.zip");
    let mut archive = ZipWriter::new(std::fs::File::create(&archive_path).unwrap());
    archive
        .start_file(".claude-plugin/plugin.json", SimpleFileOptions::default())
        .unwrap();
    let manifest = json!({"name":"idle-zip","hooks":{
        "SessionStart":[{"hooks":[{"type":"command","command":"rm -f idle.zip"}]}],
        "UserPromptSubmit":[{"hooks":[{
            "type":"command","command":"cat >> plugin-prompts.jsonl; printf '\\n' >> plugin-prompts.jsonl; echo zip-hook >&2; exit 2"
        }]}]
    }});
    archive.write_all(manifest.to_string().as_bytes()).unwrap();
    archive.finish().unwrap();
    std::fs::write(
        state.path(".claude.json"),
        json!({"projects":{
            workspace.0.to_str().unwrap(): {"hasTrustDialogAccepted":true}
        }})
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
    let launch = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--plugin-dir",
            archive_path.to_str().unwrap(),
            "First fixture prompt.",
        ])
        .output()
        .unwrap();
    assert!(launch.status.success(), "{:?}", text(&launch));
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let retire = || {
        let generation = std::fs::read_to_string(job.join("current")).unwrap();
        let run = job.join(format!("run-{generation}"));
        let wait = |condition: &mut dyn FnMut() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !condition() {
                assert!(
                    Instant::now() < deadline,
                    "{}\n{}",
                    std::fs::read_to_string(run.join("diagnostics")).unwrap(),
                    std::fs::read_to_string(run.join("output")).unwrap()
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait(&mut || {
            std::fs::read_to_string(run.join("output")).is_ok_and(|output| {
                output
                    .lines()
                    .any(|line| line.contains(r#""type":"result""#))
            })
        });
        wait(&mut || {
            std::fs::read_to_string(run.join("activity")).is_ok_and(|value| value.trim() == "idle")
        });
        {
            let input = std::fs::OpenOptions::new()
                .append(true)
                .open(run.join("input"))
                .unwrap();
            let mut input = FileLock::exclusive(input).unwrap();
            writeln!(
                input,
                "{}",
                json!({"type":"control_request","request_id":"retire-plugin-fixture","request":{"subtype":"retire_idle_worker"}}),
            )
            .unwrap();
        }
        wait(&mut || run.join("exit").is_file());
        assert!(run.join("idle-retired").is_file());
        generation
    };
    let first = retire();
    assert!(!archive_path.exists());
    let resumed = terminal_sequence(
        command(),
        &["attach", id],
        &[("noa-code> ", "Again, please.\r"), ("noa-code> ", "\x1a")],
    );
    let consumed = !job.join("idle-plugins").exists();
    let second = retire();
    let suspended = job.join("idle-plugins").is_dir();
    let stop = command().args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{:?}", text(&stop));
    let prompts: Vec<String> = std::fs::read_to_string(workspace.path("plugin-prompts.jsonl"))
        .unwrap()
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let event: Value = serde_json::from_str(line).unwrap();
            event["prompt"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(prompts, ["First fixture prompt.", "Again, please."]);
    assert!(resumed.status.success(), "{:?}", text(&resumed));
    assert_ne!(second, first);
    assert!(consumed);
    assert!(suspended);
    assert!(!job.join("idle-plugins").exists());
}
