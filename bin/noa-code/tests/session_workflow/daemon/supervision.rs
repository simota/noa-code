use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::Value;
#[cfg(target_os = "linux")]
use serde_json::json;
use std::io::{BufRead, BufReader};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::process::Stdio;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[test]
#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn daemon_host_forces_only_the_child_it_started_and_keeps_workers() {
    use std::ffi::{c_int, c_long, c_uint, c_void};
    use std::os::fd::{FromRawFd, OwnedFd};

    unsafe extern "C" {
        fn syscall(number: c_long, ...) -> c_long;
    }

    struct PausedSupervisor(OwnedFd);

    impl Drop for PausedSupervisor {
        fn drop(&mut self) {
            unsafe {
                syscall(
                    424,
                    self.0.as_raw_fd(),
                    18,
                    std::ptr::null::<c_void>(),
                    0 as c_uint,
                )
            };
        }
    }

    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    let run = |args: &[&str]| command().args(args).output().unwrap();
    let success = |args: &[&str]| {
        let output = run(args);
        assert!(output.status.success(), "{args:?}: {}", text(&output).1);
        text(&output).0
    };
    let id = "46ff4fc4-ad29-4751-af6b-87ed2456d53a";
    success(&["--bg", "--exec", "--session-id", id, "--", "sleep 60"]);
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let generation = std::fs::read_to_string(job.join("current")).unwrap();
    let worker = job.join(format!("run-{generation}/worker"));
    let original_worker = std::fs::read_to_string(&worker).unwrap();
    let daemon = std::fs::read_dir(state.path("noa-code/background-daemon"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let state_record = daemon.join("state.json");
    let original = std::fs::read(&state_record).unwrap();
    let mut record: Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(record["hosted"], true);
    let pid = c_int::try_from(record["pid"].as_u64().unwrap()).unwrap();
    let fd = unsafe { syscall(434, pid, 0 as c_uint) };
    assert!(fd >= 0, "{}", std::io::Error::last_os_error());
    let paused = PausedSupervisor(unsafe { OwnedFd::from_raw_fd(fd as c_int) });
    let sent = unsafe {
        syscall(
            424,
            paused.0.as_raw_fd(),
            19,
            std::ptr::null::<c_void>(),
            0 as c_uint,
        )
    };
    assert_eq!(sent, 0, "{}", std::io::Error::last_os_error());
    let proc = PathBuf::from(format!("/proc/{pid}/stat"));
    let deadline = Instant::now() + Duration::from_secs(3);
    let parent = loop {
        let stat = std::fs::read_to_string(&proc).unwrap();
        let fields = stat.rsplit_once(')').unwrap().1;
        if fields.starts_with(" T ") {
            break fields
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u32>()
                .unwrap();
        }
        assert!(
            Instant::now() < deadline,
            "The supervisor was not suspended."
        );
        std::thread::sleep(Duration::from_millis(20));
    };

    record["pid"] = json!(parent);
    std::fs::write(&state_record, record.to_string()).unwrap();
    let stop = ["daemon", "stop", "--any", "--keep-workers"];
    let refused = run(&stop);
    assert!(!refused.status.success());
    assert!(text(&refused).1.contains("could not be verified"));
    let reply: Value =
        serde_json::from_slice(&std::fs::read(daemon.join("force-refused.json")).unwrap()).unwrap();
    assert_eq!(reply["pid"], parent);
    std::fs::write(&state_record, original).unwrap();
    success(&stop);

    let deadline = Instant::now() + Duration::from_secs(3);
    while !std::fs::read_to_string(daemon.join("daemon.log"))
        .is_ok_and(|log| log.contains(&format!("Host stopped its supervisor process {pid}.")))
    {
        assert!(
            Instant::now() < deadline,
            "The owner did not stop its child."
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let view = terminal_sequence(command(), &["agents"], &[("New task › ", "/exit\r")]);
    assert!(view.status.success(), "{}", text(&view).1);
    assert!(success(&["daemon", "status"]).contains("Background workers: 1"));
    assert_eq!(
        std::fs::read_to_string(job.join("current")).unwrap(),
        generation
    );
    assert_eq!(std::fs::read_to_string(&worker).unwrap(), original_worker);

    let replacement: Value =
        serde_json::from_slice(&std::fs::read(&state_record).unwrap()).unwrap();
    let replacement_pid = replacement["pid"].as_u64().unwrap();
    let stat = std::fs::read_to_string(format!("/proc/{replacement_pid}/stat")).unwrap();
    let replacement_host = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<c_int>()
        .unwrap();
    let fd = unsafe { syscall(434, replacement_host, 0 as c_uint) };
    assert!(fd >= 0, "{}", std::io::Error::last_os_error());
    let replacement_host = unsafe { OwnedFd::from_raw_fd(fd as c_int) };
    let sent = unsafe {
        syscall(
            424,
            replacement_host.as_raw_fd(),
            15,
            std::ptr::null::<c_void>(),
            0 as c_uint,
        )
    };
    assert_eq!(sent, 0, "{}", std::io::Error::last_os_error());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = run(&["daemon", "status"]);
        if !status.status.success() && text(&status).0.contains("Supervisor is not running") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Terminating the host left its child running."
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let view = terminal_sequence(command(), &["agents"], &[("New task › ", "/exit\r")]);
    assert!(view.status.success(), "{}", text(&view).1);
    assert!(success(&["daemon", "status"]).contains("Background workers: 1"));
    assert_eq!(std::fs::read_to_string(&worker).unwrap(), original_worker);
    success(&["daemon", "stop", "--any"]);
}

#[test]
#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn daemon_recovers_a_stalled_supervisor_and_leaves_other_processes_running() {
    use std::os::unix::process::ExitStatusExt;

    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }

    struct Supervisor(std::process::Child);

    impl Drop for Supervisor {
        fn drop(&mut self) {
            if self.0.try_wait().is_ok_and(|status| status.is_none()) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    let state = Workspace::new();
    let workspace = Workspace::new();
    let primary = state.path("primary");
    let separate = state.path("separate");
    std::fs::create_dir(&primary).unwrap();
    std::fs::create_dir(&separate).unwrap();
    let command = |config: &Path| {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", config)
            .env("XDG_STATE_HOME", &state.0)
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    let run = |config: &Path, args: &[&str]| command(config).args(args).output().unwrap();
    let successful = |config: &Path, args: &[&str]| {
        let output = run(config, args);
        assert!(output.status.success(), "{args:?}: {}", text(&output).1);
        text(&output).0
    };
    let start = |config: &Path| {
        let child = Supervisor(
            command(config)
                .args(["daemon", "run", "--ax-screen-reader"])
                .spawn()
                .unwrap(),
        );
        let marker = format!("pid {},", child.0.id());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = run(config, &["daemon", "status"]);
            if status.status.success() && text(&status).0.contains(&marker) {
                break child;
            }
            assert!(Instant::now() < deadline, "The supervisor did not start.");
            std::thread::sleep(Duration::from_millis(20));
        }
    };

    let mut stalled = start(&primary);
    let mut other = start(&separate);
    let id = "e2529010-fab2-4617-94ba-1d585a6f5a28";
    successful(
        &primary,
        &[
            "--bg",
            "--session-id",
            id,
            "--trust-project-instructions",
            "/color red",
        ],
    );
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let generation = std::fs::read_to_string(job.join("current")).unwrap();
    let worker_path = job.join(format!("run-{generation}/worker"));
    let worker_pid = std::fs::read_to_string(&worker_path).unwrap();

    let pid = stalled.0.id();
    assert!(stalled.0.try_wait().unwrap().is_none());
    assert_eq!(unsafe { kill(i32::try_from(pid).unwrap(), 19) }, 0);
    let process = PathBuf::from(format!("/proc/{pid}/stat"));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !std::fs::read_to_string(&process)
        .unwrap()
        .rsplit_once(')')
        .is_some_and(|(_, fields)| fields.starts_with(" T "))
    {
        assert!(
            Instant::now() < deadline,
            "The supervisor was not suspended."
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let status = run(&primary, &["daemon", "status"]);
    assert!(!status.status.success(), "{}", text(&status).0);
    assert!(text(&status).1.contains("did not respond"));

    let state_record = std::fs::read_dir(state.path("noa-code/background-daemon"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join("state.json"))
        .find(|record| {
            let state: Value = serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
            state["pid"] == pid
        })
        .unwrap();
    let saved = std::fs::read(&state_record).unwrap();
    let mut replaced: Value = serde_json::from_slice(&saved).unwrap();
    replaced["pid"] = json!(other.0.id());
    std::fs::write(&state_record, replaced.to_string()).unwrap();
    let stop = ["daemon", "stop", "--any", "--keep-workers"];
    let refused = run(&primary, &stop);
    assert!(!refused.status.success(), "{}", text(&refused).0);
    assert!(text(&refused).1.contains("could not be verified"));
    assert!(other.0.try_wait().unwrap().is_none());
    assert!(stalled.0.try_wait().unwrap().is_none());
    std::fs::write(&state_record, saved).unwrap();
    successful(&primary, &stop);
    assert_eq!(stalled.0.wait().unwrap().signal(), Some(9));

    let view = terminal_sequence(
        command(&primary),
        &["agents"],
        &[("New task › ", "/exit\r")],
    );
    assert!(view.status.success(), "{}", text(&view).1);
    let status = successful(&primary, &["daemon", "status"]);
    assert!(status.contains("Background workers: 1"), "{status}");
    assert_eq!(
        std::fs::read_to_string(job.join("current")).unwrap(),
        generation
    );
    assert_eq!(std::fs::read_to_string(&worker_path).unwrap(), worker_pid);
    let attachment = terminal_sequence(
        command(&primary),
        &["attach", id],
        &[
            ("noa-code> ", "/color green\r"),
            ("Session color set to: green", "\x1a"),
        ],
    );
    assert!(attachment.status.success(), "{}", text(&attachment).1);
    assert!(
        successful(&separate, &["daemon", "status"]).contains(&format!("pid {},", other.0.id()))
    );
    successful(&primary, &["daemon", "stop", "--any"]);
    successful(&separate, &["daemon", "stop", "--any"]);
    assert!(other.0.wait().unwrap().success());
}

#[test]
fn daemon_reconnects_existing_workers_and_stops_only_its_own_configuration() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let first_config = state.path("first");
    let second_config = state.path("second");
    std::fs::create_dir(&first_config).unwrap();
    std::fs::create_dir(&second_config).unwrap();
    let command = |config: &Path| {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", config)
            .env("XDG_STATE_HOME", &state.0)
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    let run = |config: &Path, args: &[&str]| {
        let output = command(config).args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", text(&output).1);
        text(&output).0
    };
    let status = |config: &Path| run(config, &["daemon", "status"]);
    let not_running = |config: &Path| {
        let output = command(config).args(["daemon", "status"]).output().unwrap();
        assert!(!output.status.success());
        assert!(text(&output).0.contains("Supervisor is not running."));
    };
    not_running(&first_config);
    let id = "cc23b109-52ca-491f-ac1f-d576f843aff0";
    let shell_id = "20c202cc-f43b-46cd-9eb2-2893c8fcf348";
    let foreign_id = "b2022767-c45a-4c51-905e-bf4ac0ac793e";
    let start = |config: &Path, args: &[&str]| {
        command(config)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let one = start(
        &first_config,
        &[
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "/color red",
        ],
    );
    let two = start(
        &first_config,
        &["--bg", "--exec", "--session-id", shell_id, "--", "sleep 60"],
    );
    for process in [one, two] {
        let output = process.wait_with_output().unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
    }
    let original = status(&first_config);
    assert!(original.contains("Background workers: 2"), "{original}");
    not_running(&second_config);
    run(
        &second_config,
        &[
            "--bg",
            "--exec",
            "--session-id",
            foreign_id,
            "--",
            "sleep 60",
        ],
    );
    let other = status(&second_config);
    assert!(other.contains("Background workers: 1"), "{other}");
    let pid = |status: &str| {
        status
            .split_once("(pid ")
            .unwrap()
            .1
            .split(',')
            .next()
            .unwrap()
            .to_owned()
    };
    assert_ne!(pid(&original), pid(&other));

    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let generation = std::fs::read_to_string(job.join("current")).unwrap();
    let worker_file = job.join(format!("run-{generation}/worker"));
    let worker = std::fs::read_to_string(&worker_file).unwrap();
    let requires_any = command(&first_config)
        .args(["daemon", "stop"])
        .output()
        .unwrap();
    assert!(!requires_any.status.success());
    assert!(text(&requires_any).1.contains("daemon stop --any"));
    run(
        &first_config,
        &["daemon", "stop", "--any", "--keep-workers"],
    );
    not_running(&first_config);
    let view = terminal_sequence(
        command(&first_config),
        &["agents"],
        &[("New task › ", "/exit\r")],
    );
    assert!(view.status.success(), "{}", text(&view).1);
    let replacement = status(&first_config);
    assert_ne!(pid(&replacement), pid(&original));
    assert!(
        replacement.contains("Background workers: 2"),
        "{replacement}"
    );
    assert_eq!(
        std::fs::read_to_string(job.join("current")).unwrap(),
        generation
    );
    assert_eq!(std::fs::read_to_string(&worker_file).unwrap(), worker);
    let attached = terminal_sequence(
        command(&first_config),
        &["attach", id],
        &[
            ("noa-code> ", "/color blue\r"),
            ("Session color set to: blue", "\x1a"),
        ],
    );
    assert!(attached.status.success(), "{}", text(&attached).1);
    assert_eq!(std::fs::read_to_string(&worker_file).unwrap(), worker);
    let mut logs = start(&first_config, &["daemon", "logs"]);
    let mut first_line = String::new();
    BufReader::new(logs.stdout.take().unwrap())
        .read_line(&mut first_line)
        .unwrap();
    logs.kill().unwrap();
    logs.wait().unwrap();
    assert!(first_line.contains("Supervisor started"), "{first_line}");

    run(&first_config, &["daemon", "stop", "--any"]);
    not_running(&first_config);
    let rows: Vec<Value> =
        serde_json::from_str(&run(&first_config, &["agents", "--json", "--all"])).unwrap();
    for id in [id, shell_id] {
        let row = rows.iter().find(|row| row["sessionId"] == id).unwrap();
        assert_eq!(row["state"], "stopped", "{row}");
    }
    assert_eq!(
        rows.iter()
            .find(|row| row["sessionId"] == foreign_id)
            .unwrap()["state"],
        "working"
    );
    assert_eq!(pid(&status(&second_config)), pid(&other));
    run(&second_config, &["daemon", "stop", "--any"]);
}

#[test]
fn daemon_stop_says_when_the_supervisor_setting_overrides_keep_workers() {
    for disabled in [false, true] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let run = |supervisor: bool, args: &[&str]| {
            let mut command = noa_code_command(None, None);
            command
                .env("CLAUDE_CONFIG_DIR", &state.0)
                .env("XDG_STATE_HOME", &state.0)
                .env_remove("CLAUDE_CODE_DISABLE_BG_EXIT_HANDOFF")
                .current_dir(&workspace.0);
            if supervisor && disabled {
                command.env("CLAUDE_CODE_DISABLE_BG_EXIT_HANDOFF", "1");
            }
            let output = command.args(args).output().unwrap();
            assert!(output.status.success(), "{args:?}: {}", text(&output).1);
            text(&output).0
        };
        let id = "0f2d6f7c-7d0b-4a52-a9b5-8f0f6a5c2d11";
        run(
            true,
            &["--bg", "--exec", "--session-id", id, "--", "sleep 60"],
        );
        let stopped = run(false, &["daemon", "stop", "--any", "--keep-workers"]);
        assert!(stopped.contains("Supervisor stopped."), "{stopped}");
        assert_eq!(
            stopped.contains("which overrides --keep-workers"),
            disabled,
            "{stopped}"
        );
        if !disabled {
            run(false, &["stop", id]);
        }
    }
}
