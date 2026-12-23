use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

#[test]
fn daemon_log_override_requires_trust_for_relative_paths() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let config = state.path(".claude.json");
    let run = |log: &Path| {
        noa_code_command(None, None)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .current_dir(&workspace.0)
            .args(["daemon", "status", "--log-file"])
            .arg(log)
            .output()
            .unwrap()
    };
    let relative = Path::new("output.log");
    let denied = run(relative);
    assert_eq!(denied.status.code(), Some(1));
    assert!(text(&denied).1.contains("needs a trusted folder"));
    let check_status = |output: Output| {
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stderr.is_empty(), "{:?}", text(&output));
        assert!(text(&output).0.contains("Supervisor is not running."));
    };
    check_status(run(&workspace.0.join(relative)));

    let root = workspace.0.canonicalize().unwrap();
    std::fs::write(
        config,
        json!({"projects":{(root.to_str().unwrap()):{"hasTrustDialogAccepted":true}}}).to_string(),
    )
    .unwrap();
    check_status(run(relative));
    assert!(!workspace.0.join(relative).exists());
}

#[test]
fn daemon_follows_the_selected_foreground_log() {
    struct Child(std::process::Child);

    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let state = Workspace::new();
    let workspace = Workspace::new();
    let log = workspace.path("custom log.txt");
    let initial: String = (1..=12)
        .map(|n| format!("Existing log line {n}\n"))
        .collect();
    std::fs::write(&log, initial.as_bytes()).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .current_dir(&workspace.0)
            .stdin(Stdio::null())
            .arg("daemon");
        command
    };
    let mut supervisor = Child(
        command()
            .arg("--log-file")
            .arg(&log)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = command().arg("status").output().unwrap();
        if output.status.success() {
            assert!(text(&output).0.contains("Background workers: 0"));
            break;
        }
        assert_eq!(
            supervisor.0.try_wait().unwrap(),
            None,
            "{:?}",
            text(&output)
        );
        assert!(Instant::now() < deadline, "{:?}", text(&output));
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut follower = Child(
        command()
            .arg("--log-file")
            .arg(&log)
            .arg("logs")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = follower.0.stdout.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if sender.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let read_line = || receiver.recv_timeout(Duration::from_secs(5)).unwrap();
    for n in 4..=12 {
        assert_eq!(read_line(), format!("Existing log line {n}"));
    }
    assert!(read_line().starts_with("Supervisor started"));
    let stopped = command().args(["stop", "--any"]).output().unwrap();
    assert!(stopped.status.success(), "{:?}", text(&stopped));
    assert!(supervisor.0.wait().unwrap().success());
    assert_eq!(read_line(), "Supervisor stopped (keep workers: false).");
    std::fs::write(&log, "After truncation\n").unwrap();
    assert_eq!(read_line(), "After truncation");
    drop(follower);
    reader.join().unwrap();
}

#[test]
fn daemon_loads_selected_configuration_and_reloads_live_heartbeats() {
    struct Child(std::process::Child);

    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let state = Workspace::new();
    let workspace = Workspace::new();
    let default = state.path("daemon.json");
    let positional = workspace.path("positional.json");
    let flagged = workspace.path("named.json");
    for (path, marker) in [
        (&default, "defaultKey"),
        (&positional, "positionalKey"),
        (&flagged, "namedKey"),
    ] {
        std::fs::write(path, json!({(marker):true,"heartbeat":{}}).to_string()).unwrap();
    }
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .current_dir(&workspace.0)
            .stdin(Stdio::null())
            .arg("daemon");
        command
    };
    let denied = command()
        .args(["status", "--json-path", "positional.json"])
        .output()
        .unwrap();
    assert_eq!(denied.status.code(), Some(1));
    assert!(text(&denied).1.contains("needs a trusted folder"));
    let root = workspace.0.canonicalize().unwrap();
    std::fs::write(
        state.path(".claude.json"),
        json!({"projects":{(root.to_str().unwrap()):{"hasTrustDialogAccepted":true}}}).to_string(),
    )
    .unwrap();

    for (args, marker, selected) in [
        (vec!["run"], "defaultKey", &default),
        (vec!["run", "positional.json"], "positionalKey", &positional),
        (
            vec![
                "--json-path",
                flagged.to_str().unwrap(),
                "run",
                "positional.json",
            ],
            "namedKey",
            &flagged,
        ),
    ] {
        let log = workspace.path(&format!("{marker}.log"));
        let mut supervisor = Child(
            command()
                .args(args)
                .arg("--log-file")
                .arg(&log)
                .spawn()
                .unwrap(),
        );
        let observe = |needle: &str| {
            let deadline = Instant::now() + Duration::from_secs(7);
            loop {
                let text = std::fs::read_to_string(&log).unwrap_or_default();
                if text.contains(needle) {
                    return text;
                }
                assert!(Instant::now() < deadline, "{needle} missing in {text}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let startup = observe("Daemon heartbeat: 1 configured");
        assert!(
            startup.contains(&format!("configuration key {marker:?}")),
            "{startup}"
        );
        assert_eq!(
            startup.matches("Unknown daemon configuration key").count(),
            1
        );
        std::fs::write(selected, "{").unwrap();
        observe("expected valid JSON");
        let status = command().arg("status").output().unwrap();
        assert!(status.status.success(), "{:?}", text(&status));
        std::fs::write(
            selected,
            json!({"heartbeat":[{},{}],"scheduled":{"tasks":[]},"remoteControl":{"dir":"."}})
                .to_string(),
        )
        .unwrap();
        let reloaded = observe("Daemon heartbeat: 2 configured");
        assert!(reloaded.contains("Daemon scheduled tasks loaded: 0 enabled."));
        assert!(reloaded.contains("Daemon remoteControl workers are unavailable"));
        std::fs::remove_file(selected).unwrap();
        observe("Daemon configuration loaded: 0 heartbeat workers.");
        let stopped = command().args(["stop", "--any"]).output().unwrap();
        assert!(stopped.status.success(), "{:?}", text(&stopped));
        assert!(supervisor.0.wait().unwrap().success());
    }
}

#[test]
#[cfg(target_os = "linux")]
fn daemon_uninstall_removes_only_its_user_unit_and_restores_it_after_failed_reload() {
    let home = Workspace::new();
    let registry = home.path("config/systemd/user");
    let bin = home.path("bin");
    std::fs::create_dir_all(&registry).unwrap();
    std::fs::create_dir(&bin).unwrap();
    let manager = bin.join("systemctl");
    noa_code_tools::subprocess::write_executable(
        &manager,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$NOA_TEST_MANAGER_LOG\"\nif [ \"$2\" = \"daemon-reload\" ] && [ \"$NOA_TEST_RELOAD_FAIL\" = yes ]; then\n  exit 9\nfi\n",
    )
    .unwrap();
    let calls = home.path("calls");
    let run = |reload_fails| {
        noa_code_command(None, None)
            .current_dir(&home.0)
            .env("HOME", &home.0)
            .env("CLAUDE_CONFIG_DIR", &home.0)
            .env("XDG_CONFIG_HOME", home.path("config"))
            .env("XDG_STATE_HOME", &home.0)
            .env("PATH", &bin)
            .env("NOA_TEST_MANAGER_LOG", &calls)
            .env(
                "NOA_TEST_RELOAD_FAIL",
                if reload_fails { "yes" } else { "no" },
            )
            .args(["daemon", "uninstall"])
            .output()
            .unwrap()
    };
    let unit = registry.join("noa-code-daemon.service");
    let other = registry.join("other.service");
    let source = home.path("noa-unit.service");
    std::fs::write(
        &source,
        "[Service]\nExecStart=/usr/bin/noa-code daemon run\n",
    )
    .unwrap();
    std::fs::write(&other, "unchanged").unwrap();
    std::os::unix::fs::symlink(&source, &unit).unwrap();
    let failed = run(true);
    assert_eq!(failed.status.code(), Some(1));
    assert!(text(&failed).1.contains("Reloading user services failed"));
    assert_eq!(std::fs::read_link(&unit).unwrap(), source);

    for _ in 0..2 {
        let removed = run(false);
        assert!(removed.status.success(), "{:?}", text(&removed));
        assert_eq!(text(&removed).0.trim(), "uninstalled");
        assert!(std::fs::symlink_metadata(&unit).is_err());
    }
    assert!(source.is_file());
    assert_eq!(std::fs::read_to_string(other).unwrap(), "unchanged");
    assert_eq!(
        std::fs::read_to_string(calls).unwrap(),
        "--user disable --now noa-code-daemon.service\n--user daemon-reload\n".repeat(2)
    );
}
