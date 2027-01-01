use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::bash_batch;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::process::Stdio;
use std::time::Duration;

#[test]
fn print_emits_the_first_result_while_background_bash_is_still_waiting() {
    let workspace = Workspace::new();
    std::fs::write(
        workspace.path("job.sh"),
        "echo x >> launches; while [ ! -f release ]; do sleep .02; done; echo end-marker",
    )
    .unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "bash-job",
            "bash",
            json!({"command":". ./job.sh","run_in_background":true,"timeout":15000}),
        )]),
        reply("Bash is running.", "end_turn"),
        reply("Bash has finished.", "end_turn"),
    ]);
    let mut process = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("TMPDIR", &workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--settings",
            r#"{"permissions":{"allow":["Bash(. ./job.sh)"]}}"#,
            "Run the fixture command.",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = process.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            send.send(line.unwrap()).unwrap();
        }
    });
    let first = receive.recv_timeout(Duration::from_secs(5));
    let still_running = process.try_wait().unwrap().is_none();
    std::fs::write(workspace.path("release"), "").unwrap();
    assert!(process.wait().unwrap().success());
    reader.join().unwrap();
    assert_eq!(first.unwrap(), "Bash is running.");
    assert!(still_running);
    assert_eq!(
        receive.try_iter().collect::<Vec<_>>(),
        ["Bash has finished."]
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("launches")).unwrap(),
        "x\n"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[1]["messages"].to_string().contains("Task ID:"));
    assert!(requests[2]["messages"].to_string().contains("end-marker"));
}

#[test]
fn shell_mode_runs_locally_and_records_both_streams_with_the_working_directory() {
    let workspace = Workspace::new();
    let child_path = workspace.path("child");
    std::fs::create_dir(&child_path).unwrap();
    let transcript = workspace.path("shell.jsonl");
    let mut process = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "repl",
            "--plain",
            "--permission-mode",
            "default",
            "--settings",
            r#"{"respondToBashCommands":false}"#,
            "--session",
        ])
        .arg(&transcript)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    process
        .stdin
        .take()
        .unwrap()
        .write_all(b"!printf separate-out; printf separate-err >&2\n! cd child\n! pwd\n/exit\n")
        .unwrap();
    let output = process.wait_with_output().unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let (stdout, _) = text(&output);
    assert!(stdout.contains("separate-out"));
    assert!(stdout.contains("separate-err"));
    assert!(stdout.contains(child_path.to_str().unwrap()));
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    let texts = saved
        .messages
        .iter()
        .flat_map(|message| message.blocks.iter())
        .filter_map(|block| {
            if let noa_code_core::Block::Text(text) = block {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(
        texts,
        [
            "<bash-input>printf separate-out; printf separate-err &gt;&amp;2</bash-input>",
            "<bash-stdout>separate-out</bash-stdout><bash-stderr>separate-err</bash-stderr>",
            "<bash-input>cd child</bash-input>",
            "<bash-stdout></bash-stdout><bash-stderr></bash-stderr>",
            "<bash-input>pwd</bash-input>",
            &format!(
                "<bash-stdout>{}\n</bash-stdout><bash-stderr></bash-stderr>",
                child_path.display()
            ),
        ]
    );
}

#[test]
fn resuming_the_cli_preserves_prior_file_reads_when_bash_displays_another_file() {
    use std::os::unix::ffi::OsStrExt;

    let workspace = Workspace::new();
    let transcript = workspace.path("file-reads.jsonl");
    let first = workspace.path("first.txt");
    let second = workspace.path("second.txt");
    std::fs::write(&first, "first fixture\n").unwrap();
    std::fs::write(&second, "second fixture\n").unwrap();
    for (mode, input, expected) in [
        ("--session", "! cat first.txt\n/exit\n", "first fixture"),
        ("--resume", "! cat second.txt\n/exit\n", "second fixture"),
    ] {
        let mut child = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("XDG_STATE_HOME", &workspace.0)
            .args([
                "repl",
                "--plain",
                "--permission-mode",
                "default",
                "--settings",
                r#"{"respondToBashCommands":false}"#,
                mode,
            ])
            .arg(&transcript)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stderr}");
        assert!(stdout.contains(expected), "{stdout}");
    }

    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    let reads = saved.context.file_reads.unwrap();
    let observed: Vec<Vec<u8>> = reads
        .as_array()
        .unwrap()
        .iter()
        .map(|read| serde_json::from_value(read[0].clone()).unwrap())
        .collect();
    assert_eq!(
        observed,
        [first, second]
            .map(|path| { path.canonicalize().unwrap().as_os_str().as_bytes().to_vec() })
    );
}

#[test]
fn plugin_bins_preserve_bash_read_tracking_for_unrelated_commands_and_absolute_viewers() {
    let workspace = Workspace::new();
    let plugin = workspace.path("fixture");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"viewer-fixture"}"#,
    )
    .unwrap();
    std::fs::create_dir(plugin.join("bin")).unwrap();
    let viewer = plugin.join("bin/cat");
    noa_code_tools::subprocess::write_executable(&viewer, "#!/bin/sh\nprintf 'plugin viewer\\n'\n")
        .unwrap();
    for (file, text) in [
        ("first.txt", "first fixture\n"),
        ("ambiguous.txt", "ambiguous fixture\n"),
        ("last.txt", "last fixture\n"),
    ] {
        std::fs::write(workspace.path(file), text).unwrap();
    }
    let transcript = workspace.path("fixture-reads.jsonl");
    let mut child = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "repl",
            "--plain",
            "--permission-mode",
            "default",
            "--settings",
            r#"{"respondToBashCommands":false}"#,
        ])
        .arg("--plugin-dir")
        .arg(plugin)
        .arg("--session")
        .arg(&transcript)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"! head -n 1 first.txt\n! cat ambiguous.txt\n! /bin/cat last.txt\n/exit\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("ambiguous fixture"), "{stdout}");
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    let reads = saved.context.file_reads.unwrap();
    let observed: Vec<Vec<u8>> = reads
        .as_array()
        .unwrap()
        .iter()
        .map(|read| serde_json::from_value(read[0].clone()).unwrap())
        .collect();
    assert_eq!(
        observed,
        ["first.txt", "last.txt"].map(|path| workspace.path(path).as_os_str().as_bytes().to_vec())
    );
}

#[test]
fn shell_mode_responds_with_the_recorded_output_after_the_local_command() {
    let workspace = Workspace::new();
    let transcript = workspace.path("shell-replies.jsonl");
    let server = FakeAnthropic::answering(&["First shell reply.", "Second shell reply."]);
    let mut process = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "repl",
            "--plain",
            "--permission-mode",
            "default",
            "--session",
        ])
        .arg(&transcript)
        .arg("! printf x >> ran; printf first-out; printf first-err >&2; exit 4")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    process
        .stdin
        .take()
        .unwrap()
        .write_all(b"! printf y >> ran; printf next-out\n/exit\n")
        .unwrap();
    let output = process.wait_with_output().unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    assert_eq!(
        std::fs::read_to_string(workspace.path("ran")).unwrap(),
        "xy"
    );
    let (stdout, _) = text(&output);
    assert!(stdout.contains("First shell reply."));
    assert!(stdout.contains("Second shell reply."));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0]["messages"],
        json!([{"role":"user","content":[
            {"type":"text","text":"<bash-input>printf x &gt;&gt; ran; printf first-out; printf first-err &gt;&amp;2; exit 4</bash-input>"},
            {"type":"text","text":"<bash-stdout>first-out</bash-stdout><bash-stderr>first-err\nExit code 4</bash-stderr>"}
        ]}]),
    );
    assert_eq!(
        requests[1]["messages"][2]["content"],
        json!([
            {"type":"text","text":"<bash-input>printf y &gt;&gt; ran; printf next-out</bash-input>"},
            {"type":"text","text":"<bash-stdout>next-out</bash-stdout><bash-stderr></bash-stderr>"}
        ]),
    );
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    assert_eq!(saved.messages.len(), 4);
    assert_eq!(saved.task_inputs.len(), 2);
}

#[test]
fn bash_returns_to_the_project_directory_when_the_option_is_on() {
    let option = "CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR";
    for (process, settings) in [("on", json!({})), ("off", json!({"env":{option:"on"}}))] {
        let workspace = Workspace::new();
        std::fs::create_dir(workspace.path("inner-directory")).unwrap();
        let server = FakeAnthropic::serving(vec![
            bash_batch(&[("enter", "cd inner-directory")]),
            bash_batch(&[("where", "pwd")]),
            reply("Done.", "end_turn"),
        ]);
        let output = noa_code_command(Some(&server), None)
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env(option, process)
            .args(["-p", "--permission-mode", "bypassPermissions", "--settings"])
            .arg(settings.to_string())
            .arg("Run the fixture commands.")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let result = server.requests()[2]["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .to_string();
        assert!(result.contains("exit: 0"), "{process}: {result}");
        assert!(!result.contains("inner-directory"), "{process}: {result}");
    }
}
