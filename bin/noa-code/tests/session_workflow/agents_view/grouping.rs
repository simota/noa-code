use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, Instant};

#[test]
fn agents_view_persists_grouping_and_dispatches_to_the_focused_directory() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let alpha = workspace.path("alpha");
    let beta = workspace.path("beta");
    std::fs::create_dir(&alpha).unwrap();
    std::fs::create_dir(&beta).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    let launch = |directory: &Path, name, script| {
        let output = command()
            .args(["--bg", "--exec", "--name", name, "--cwd"])
            .arg(directory)
            .args(["--", script])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
    };
    launch(&alpha, "Alpha fixture", "printf '%s\\n' done");
    launch(&beta, "Beta fixture", "printf '%s\\n' done");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = command()
            .args(["agents", "--all", "--json"])
            .output()
            .unwrap();
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
        if rows.len() == 2 && rows.iter().all(|row| row["state"] == "done") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "shell fixtures did not finish: {rows:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    launch(&beta, "Live fixture", "sleep 30");
    let original = terminal_sequence(command(), &["agents"], &[("New task › ", "\x1b")]);
    assert!(original.status.success(), "{}", text(&original).1);
    let screen = text(&original).1;
    assert!(
        screen.find("▾ Working").unwrap() < screen.find("▾ Completed").unwrap(),
        "{screen}"
    );

    let heading = format!("▾ {}", alpha.display());
    let switched = terminal_sequence(
        command(),
        &["agents"],
        &[("New task › ", "\x13"), (&heading, "\x1b")],
    );
    assert!(switched.status.success(), "{}", text(&switched).1);
    let focused = format!("› ▾ {}", alpha.display());
    let focused_beta = format!("› ▾ {}", beta.display());
    let collapsed = format!("› ▸ {}", alpha.display());
    let reopened = terminal_sequence(
        command(),
        &["agents"],
        &[
            (&heading, "\x1b[1;3B"),
            (&focused, "\x1b[1;3B"),
            (&focused_beta, "\x1b[1;3A"),
            (&focused, "\r"),
            (&collapsed, "n:Alpha"),
            ("›   Completed   Alpha fixture", "\x03"),
            (&collapsed, "!pwd > dispatched-here\r"),
            ("Background shell ", "\x1b"),
        ],
    );
    assert!(reopened.status.success(), "{}", text(&reopened).1);
    let screen = text(&reopened).1;
    let collapsed_frame = screen
        .split_once(&collapsed)
        .and_then(|(_, rest)| rest.split_once("\x1b[?2026l"))
        .unwrap()
        .0;
    assert!(
        !collapsed_frame.contains("Alpha fixture"),
        "{collapsed_frame}"
    );
    let reported = alpha.join("dispatched-here");
    let deadline = Instant::now() + Duration::from_secs(5);
    let directory = loop {
        if let Ok(directory) = std::fs::read_to_string(&reported)
            && directory.ends_with('\n')
        {
            break directory;
        }
        assert!(
            Instant::now() < deadline,
            "dispatch did not use the selected directory"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(directory.trim(), alpha.to_str().unwrap());
    let stopped = command().args(["stop", "Live fixture"]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let switched_back = terminal_sequence(
        command(),
        &["agents"],
        &[(&heading, "\x13"), ("▾ Completed", "\x1b")],
    );
    assert!(switched_back.status.success(), "{}", text(&switched_back).1);
    let reopened = terminal_sequence(command(), &["agents"], &[("New task › ", "\x1b")]);
    assert!(reopened.status.success(), "{}", text(&reopened).1);
    assert!(text(&reopened).1.contains("▾ Completed"));
}

#[test]
fn agents_view_alt_digit_opens_sessions_in_the_focused_directory_and_filtered_order() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let alpha = workspace.path("alpha");
    let beta = workspace.path("beta");
    std::fs::create_dir(&alpha).unwrap();
    std::fs::create_dir(&beta).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    for (cwd, name, script) in [
        (&alpha, "Alpha earlier", "printf 'alpha-earlier-result'"),
        (&beta, "Beta only", "printf 'beta-only-result'"),
        (&alpha, "Alpha recent", "printf 'alpha-recent-result'"),
    ] {
        let started = command()
            .args(["--bg", "--exec", "--name", name, "--", script])
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(started.status.success(), "{}", text(&started).1);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = command()
            .args(["agents", "--all", "--json"])
            .output()
            .unwrap();
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
        if rows.len() == 3 && rows.iter().all(|row| row["state"] == "done") {
            break;
        }
        assert!(Instant::now() < deadline, "{rows:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
    let focused = format!("› ▾ {}", alpha.display());
    let output = terminal_sequence(
        command(),
        &["agents"],
        &[
            ("New task › ", "?"),
            ("Ctrl+F find", "n:Beta"),
            ("›   Completed   Beta only", "\x15"),
            ("New task › ", "\x1b9\x1b1"),
            ("Ctrl+Z to detach", ""),
            ("beta-only-result", "\x1a"),
            ("›   Completed   Beta only", "\x13\x1b[H"),
            (&focused, "\x1b2"),
            ("Ctrl+Z to detach", ""),
            ("alpha-earlier-result", "\x1a"),
            ("›   Completed   Alpha earlier", "n:earlier"),
            ("New task › n:earlier", "\x1b1"),
            ("Ctrl+Z to detach", ""),
            ("alpha-earlier-result", "\x1a"),
            ("New task › n:earlier", "\x15/exit\r"),
        ],
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Alt+1–9 open in directory"), "{screen}");

    let scoped = terminal_sequence(
        command(),
        &["agents", "--cwd", beta.to_str().unwrap()],
        &[
            ("New task › ", "\x1b1"),
            ("Ctrl+Z to detach", ""),
            ("beta-only-result", "\x1a"),
            ("New task › ", "\x1b"),
        ],
    );
    assert!(scoped.status.success(), "{}", text(&scoped).1);
}

#[test]
fn agents_view_pins_sessions_above_work_and_restores_their_group_on_unpin() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let other = workspace.path("other");
    std::fs::create_dir(&other).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    for (cwd, name, script) in [
        (&other, "Saved session", "printf 'saved-result'"),
        (&workspace.0, "Active session", "sleep 30"),
    ] {
        let output = command()
            .args(["--bg", "--exec", "--name", name, "--", script])
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = command()
            .args(["agents", "--all", "--json"])
            .output()
            .unwrap();
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
        if rows.iter().any(|row| row["state"] == "done")
            && rows.iter().any(|row| row["state"] == "working")
        {
            break;
        }
        assert!(Instant::now() < deadline, "{rows:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let pinned = terminal_sequence(
        command(),
        &["agents"],
        &[
            ("New task › ", "n:Saved"),
            ("New task › n:Saved", ""),
            ("›   Completed   Saved session", "\x15\x14"),
            ("›*  Completed   Saved session", "\x1b"),
        ],
    );
    assert!(pinned.status.success(), "{}", text(&pinned).1);
    let screen = text(&pinned).1;
    let frame = screen.rsplit("\x1b[?2026h").next().unwrap();
    assert!(
        frame.find("▾ Pinned").is_some_and(|pinned| {
            pinned < frame.find("Saved session").unwrap()
                && frame.find("Saved session").unwrap() < frame.find("▾ Working").unwrap()
        }),
        "{frame}"
    );
    assert!(!frame.contains("▾ Completed"), "{frame}");

    let scoped = terminal_sequence(
        command(),
        &["agents", "--cwd", workspace.0.to_str().unwrap()],
        &[("New task › ", "\x1b")],
    );
    assert!(scoped.status.success(), "{}", text(&scoped).1);
    let screen = text(&scoped).1;
    assert!(screen.contains("Active session"), "{screen}");
    assert!(!screen.contains("▾ Pinned"), "{screen}");

    let unpinned = terminal_sequence(
        command(),
        &["agents"],
        &[
            ("▾ Pinned", "s:pinned s:done"),
            ("New task › s:pinned s:done", ""),
            ("›*  Completed   Saved session", "\x1b1"),
            ("Ctrl+Z to detach", ""),
            ("saved-result", "\x1a"),
            ("New task › s:pinned s:done", "\x15\x14"),
            ("›   Completed   Saved session", "\x1b"),
        ],
    );
    assert!(unpinned.status.success(), "{}", text(&unpinned).1);
    let screen = text(&unpinned).1;
    let frame = screen.rsplit("\x1b[?2026h").next().unwrap();
    assert!(frame.contains("▾ Completed"), "{frame}");
    assert!(!frame.contains("▾ Pinned"), "{frame}");
    let stopped = command().args(["stop", "Active session"]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
}
