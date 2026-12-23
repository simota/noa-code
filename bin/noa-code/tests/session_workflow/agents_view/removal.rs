use crate::support::cli::noa_code_command;
#[cfg(target_os = "linux")]
use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
#[cfg(target_os = "linux")]
use std::os::unix::fs::DirBuilderExt;
#[cfg(target_os = "linux")]
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn agents_view_removes_only_confirmed_group_members_and_keeps_refused_sessions() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let elsewhere = workspace.path("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    workspace.init_git();
    workspace.git(&[
        "-c",
        "user.name=Noa Test",
        "-c",
        "user.email=noa@example.invalid",
        "commit",
        "--allow-empty",
        "-qm",
        "fixture",
    ]);
    let clean = "71acb2c9-337c-443e-b956-a5eb37510536";
    let dirty = "6f0c4626-c8ec-4630-b6a7-eafc4f44ffb1";
    let restart = "da093e00-79a7-4c1d-b638-e9ba969420b4";
    let command = {
        let cwd = workspace.0.clone();
        let state = state.0.clone();
        move || {
            let mut command = noa_code_command(None, None);
            command
                .env("XDG_STATE_HOME", &state)
                .env("ANTHROPIC_API_KEY", "local-fixture")
                .env("ANTHROPIC_BASE_URL", "not a URL")
                .env("TERM", "xterm")
                .current_dir(&cwd);
            command
        }
    };
    let transcript = |id| state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    for (id, name, color) in [
        (clean, "Clean member", "red"),
        (restart, "Restarted member", "green"),
        (dirty, "Protected member", "blue"),
    ] {
        let launched = command()
            .args([
                "--bg",
                "--session-id",
                id,
                "--name",
                name,
                "--trust-project-instructions",
            ])
            .arg(format!("/color {color}"))
            .output()
            .unwrap();
        assert!(launched.status.success(), "{}", text(&launched).1);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !noa_code_agent::Session::read(&transcript(id))
            .is_ok_and(|saved| saved.context.color.as_deref() == Some(color))
        {
            assert!(Instant::now() < deadline, "{name} did not save its color");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    let worktree = |id| workspace.path(&format!(".claude/worktrees/background-{id}"));
    let dirty_file = worktree(dirty).join("keep.txt");
    std::fs::write(&dirty_file, "local work").unwrap();
    let outside = command()
        .args(["--bg", "--exec", "--name", "Outside group", "--cwd"])
        .arg(&elsewhere)
        .args(["--", "sleep 30"])
        .output()
        .unwrap();
    assert!(outside.status.success(), "{}", text(&outside).1);
    let rows = || {
        let output = command()
            .args(["agents", "--all", "--json"])
            .output()
            .unwrap();
        serde_json::from_slice::<Vec<Value>>(&output.stdout).unwrap()
    };
    let heading = format!("▾ {}", workspace.0.display());
    let focused = format!("› {heading}");
    let collapsed = format!("› ▸ {}", workspace.0.display());
    let confirm = "Remove 3 sessions from Agent View?";
    let cancelled = terminal_sequence(
        command(),
        &["agents"],
        &[
            ("New task › ", "\x13"),
            (&heading, "\x1b[1;3B"),
            (&focused, "\x18"),
            (confirm, "\r"),
            ("New task › ", "\x1b"),
        ],
    );
    assert!(cancelled.status.success(), "{}", text(&cancelled).1);
    assert!(rows().iter().all(|row| row["state"] == "working"));
    assert_eq!(rows().len(), 4);

    let late_command = command.clone();
    let mut steps = 0;
    let removed = drive_terminal(command(), &["agents"], false, move |bytes| {
        let (marker, send) = [
            (&heading[..], "\x1b[1;3B"),
            (&focused[..], "\r"),
            (&collapsed[..], "\x18"),
            (confirm, "\x1b[B\r"),
            ("Removed 1 of 3 sessions", "\x1b"),
        ]
        .get(steps)
        .copied()?;
        let end = terminal_prompt(bytes, marker)?;
        if marker == confirm {
            let late = late_command()
                .args(["--bg", "--exec", "--name", "Joined later", "--", "sleep 30"])
                .output()
                .unwrap();
            assert!(late.status.success(), "{}", text(&late).1);
            let respawned = late_command()
                .args(["respawn", restart, "--trust-project-instructions"])
                .output()
                .unwrap();
            assert!(respawned.status.success(), "{}", text(&respawned).1);
        }
        steps += 1;
        Some((end, send.into()))
    });
    assert!(removed.status.success(), "{}", text(&removed).1);
    assert!(
        text(&removed).1.contains("local files or changes"),
        "{}",
        text(&removed).1
    );
    assert!(!worktree(clean).exists());
    assert_eq!(std::fs::read_to_string(dirty_file).unwrap(), "local work");
    let saved = noa_code_agent::Session::read(&transcript(clean)).unwrap();
    assert_eq!(saved.config.cwd, workspace.0);
    assert_eq!(saved.context.color.as_deref(), Some("red"));
    assert!(transcript(dirty).is_file());
    let remaining = rows();
    assert_eq!(remaining.len(), 4, "{remaining:?}");
    assert!(remaining.iter().all(|row| row["state"] == "working"));
    for name in [
        "Protected member",
        "Outside group",
        "Joined later",
        "Restarted member",
    ] {
        assert!(remaining.iter().any(|row| row["name"] == name));
        let stopped = command().args(["stop", name]).output().unwrap();
        assert!(stopped.status.success(), "{}", text(&stopped).1);
    }
}

#[test]
fn agents_view_escape_cancels_only_single_session_removal() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "184f322f-d9d2-4cf9-addb-d245f01a6493";
    let command = {
        let state = state.0.clone();
        let cwd = workspace.0.clone();
        move || {
            let mut command = noa_code_command(None, None);
            command
                .env("XDG_STATE_HOME", &state)
                .env("ANTHROPIC_API_KEY", "local-fixture")
                .env("ANTHROPIC_BASE_URL", "not a URL")
                .env("TERM", "xterm")
                .current_dir(&cwd);
            command
        }
    };
    let launched = command()
        .args([
            "--bg",
            "--session-id",
            id,
            "--name",
            "Pending removal",
            "--trust-project-instructions",
            "/color red",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{}", text(&launched).1);
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !noa_code_agent::Session::read(&transcript)
        .is_ok_and(|saved| saved.context.color.as_deref() == Some("red"))
    {
        assert!(Instant::now() < deadline, "session did not save its color");
        std::thread::sleep(Duration::from_millis(25));
    }

    let status = command.clone();
    let mut steps = 0;
    let output = drive_terminal(command(), &["agents"], false, move |bytes| {
        let (marker, send) = [
            ("Pending removal  ·  ", "\x1b[B "),
            ("Reply › ", "draft reply\x18"),
            ("Stopped · Ctrl+X again to remove", "\x1b"),
            ("Removal canceled.", ""),
            ("Reply › draft reply", "\x18"),
            ("Stopped · Ctrl+X again to remove", "\x18"),
            ("Removed background session 184f322f", "\x03"),
            ("New task › ", "\x1b"),
        ]
        .get(steps)
        .copied()?;
        let end = terminal_prompt(bytes, marker)?;
        if marker == "Removal canceled." {
            let listed = status()
                .args(["agents", "--all", "--json"])
                .output()
                .unwrap();
            let rows: Vec<Value> = serde_json::from_slice(&listed.stdout).unwrap();
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0]["state"], "stopped");
        }
        steps += 1;
        Some((end, send.into()))
    });
    assert!(output.status.success(), "{}", text(&output).1);
    let listed = command()
        .args(["agents", "--all", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&listed.stdout).unwrap(),
        json!([])
    );
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    assert!(saved.messages.is_empty());
    assert_eq!(saved.context.color.as_deref(), Some("red"));
}

#[test]
fn agents_view_keeps_removal_confirmation_after_a_failed_stop() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "6ee3460e-5388-41ab-b0c9-89d44f0e6463";
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    let launched = command()
        .args([
            "--bg",
            "--exec",
            "--session-id",
            id,
            "--name",
            "Recoverable stop",
            "--",
            "sleep 30",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{}", text(&launched).1);
    let directory = state.path(&format!("noa-code/background-sessions/{id}"));
    let held = std::fs::File::open(directory).unwrap();
    let held = FileLock::exclusive(held).unwrap();
    let mut held = Some(held);
    let mut step = 0;
    let output = drive_terminal(command(), &["agents"], false, move |bytes| {
        let (marker, send) = [
            ("Recoverable stop  ·  ", "\x1b[B\x18"),
            ("Stop failed · Ctrl+X again to remove", "\x18"),
            ("Removed background session 6ee3460e", "\x1b"),
        ]
        .get(step)
        .copied()?;
        let end = terminal_prompt(bytes, marker)?;
        if step == 1 {
            drop(held.take());
        }
        step += 1;
        Some((end, send.into()))
    });
    assert!(output.status.success(), "{}", text(&output).1);
    let listed = command()
        .args(["agents", "--all", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&listed.stdout).unwrap(),
        json!([])
    );
}

#[test]
#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn agents_view_forces_only_the_confirmed_unresponsive_worker() {
    use std::os::unix::process::ExitStatusExt;

    struct TestChild(std::process::Child);

    impl Drop for TestChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "19b844da-edac-4be3-b655-a0b60cf234c4";
    let generation = "0c483e9c-2721-44ac-96cf-4616d30cc534";
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run = job.join(format!("run-{generation}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&run)
        .unwrap();
    std::fs::write(job.join("current"), generation).unwrap();
    std::fs::write(
        job.join("job.json"),
        json!({
            "id": &id[..8], "sessionId": id, "kind": "background",
            "cwd": workspace.0, "name": "Paused worker", "startedAt": 1,
        })
        .to_string(),
    )
    .unwrap();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
        command
    };
    for name in ["lock", "input"] {
        std::fs::File::create(run.join(name)).unwrap();
    }
    let mut worker = TestChild(
        command()
            .args([
                "background-worker",
                id,
                generation,
                "--",
                "--bg",
                "--trust-project-instructions",
                "/color green",
            ])
            .stdout(std::fs::File::create(run.join("output")).unwrap())
            .stderr(std::fs::File::create(run.join("diagnostics")).unwrap())
            .spawn()
            .unwrap(),
    );
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !noa_code_agent::Session::read(&transcript)
        .is_ok_and(|saved| saved.context.color.as_deref() == Some("green"))
    {
        assert!(Instant::now() < deadline, "worker did not save its color");
        std::thread::sleep(Duration::from_millis(20));
    }
    let stopped = Command::new("kill")
        .args(["-STOP", &worker.0.id().to_string()])
        .status()
        .unwrap();
    assert!(stopped.success());
    let mut unrelated = TestChild(Command::new("sleep").arg("30").spawn().unwrap());
    let replacement_pid = unrelated.0.id();
    let mut step = 0;
    let screen = drive_terminal(command(), &["agents"], false, move |bytes| {
        let (marker, keys) = [
            ("Paused worker  ·  ", "\x1b[B\x18"),
            ("Stop failed · Ctrl+X again to remove", "\x18"),
            ("Removed background session 19b844da", "\x1b"),
        ]
        .get(step)
        .copied()?;
        let end = terminal_prompt(bytes, marker)?;
        if step == 1 {
            std::fs::write(run.join("worker"), format!("{replacement_pid}\n")).unwrap();
        }
        step += 1;
        Some((end, keys.into()))
    });
    assert!(screen.status.success(), "{}", text(&screen).1);
    assert_eq!(worker.0.try_wait().unwrap().unwrap().signal(), Some(9));
    assert!(unrelated.0.try_wait().unwrap().is_none());
    assert!(!job.exists());
    assert_eq!(
        noa_code_agent::Session::read(&transcript)
            .unwrap()
            .context
            .color
            .as_deref(),
        Some("green")
    );
}

#[test]
#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn agents_view_supervisor_terminates_its_child_without_trusting_the_worker_pid() {
    use std::ffi::{c_int, c_long, c_uint, c_void};
    use std::os::fd::{FromRawFd, OwnedFd};

    unsafe extern "C" {
        fn syscall(number: c_long, ...) -> c_long;
    }

    struct PausedWorker(OwnedFd);

    impl PausedWorker {
        fn signal(&self, signal: c_int) -> std::io::Result<()> {
            let sent = unsafe {
                syscall(
                    424,
                    self.0.as_raw_fd(),
                    signal,
                    std::ptr::null::<c_void>(),
                    0 as c_uint,
                )
            };
            if sent == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        }
    }

    impl Drop for PausedWorker {
        fn drop(&mut self) {
            let _ = self.signal(18);
        }
    }

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "d24e0d33-5db6-4ebc-ac4c-82838eeb1f00";
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
        command
    };
    let launched = command()
        .args([
            "--bg",
            "--session-id",
            id,
            "--name",
            "Supervised fixture",
            "--trust-project-instructions",
            "/color blue",
        ])
        .output()
        .unwrap();
    assert!(launched.status.success(), "{}", text(&launched).1);
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run_id = std::fs::read_to_string(job.join("current")).unwrap();
    let run = job.join(format!("run-{run_id}"));
    let supervisor =
        std::fs::File::open(run.join("supervisor")).expect("the launched worker has a supervisor");
    assert!(noa_code_core::file_lock::held_exclusively(&supervisor).unwrap());
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !noa_code_agent::Session::read(&transcript)
        .is_ok_and(|saved| saved.context.color.as_deref() == Some("blue"))
    {
        assert!(Instant::now() < deadline, "worker did not save its color");
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid: c_int = std::fs::read_to_string(run.join("worker"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let fd = unsafe { syscall(434, pid, 0 as c_uint) };
    assert!(fd >= 0, "{}", std::io::Error::last_os_error());
    let worker = PausedWorker(unsafe { OwnedFd::from_raw_fd(fd as c_int) });
    worker.signal(19).unwrap();
    std::fs::write(run.join("worker"), format!("{}\n", std::process::id())).unwrap();
    let screen = terminal_sequence(
        command(),
        &["agents"],
        &[
            ("Supervised fixture  ·  ", "\x1b[B\x18"),
            ("Stop failed · Ctrl+X again to remove", "\x18"),
            ("Removed background session d24e0d33", "\x1b"),
        ],
    );
    assert!(screen.status.success(), "{}", text(&screen).1);
    assert!(!job.exists());
    let deadline = Instant::now() + Duration::from_secs(2);
    while worker.signal(0).is_ok() {
        assert!(
            Instant::now() < deadline,
            "the confirmed worker was not reaped"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        noa_code_agent::Session::read(&transcript)
            .unwrap()
            .context
            .color
            .as_deref(),
        Some("blue")
    );
}
