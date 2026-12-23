use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

#[test]
fn missing_teammate_terminal_prompts_and_notifies_before_in_process_launch() {
    let workspace = Workspace::new();
    let empty_path = workspace.path("bin");
    std::fs::create_dir(&empty_path).unwrap();
    let launch = json!({"description":"Review the fixture","prompt":"Check the example.",
        "subagent_type":"general-purpose","name":"fixture-reviewer"});
    let server = FakeAnthropic::serving(vec![
        tool_batch([("teammate", "Agent", launch)]),
        reply("Fixture turn completed.", "end_turn"),
        reply("Fixture turn completed.", "end_turn"),
        reply("Teammate completion received.", "end_turn"),
    ]);
    let osc = "\x1b]777;notify;Teammate setup fixture;Waiting\x07";
    let settings = json!({
        "env":{"CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS":"1"},
        "teammateMode":"tmux",
        "preferredNotifChannel":"notifications_disabled",
        "hooks":{"Notification":[{"matcher":"agent_needs_input","hooks":[{
            "type":"command","command":"/bin/sh","args":[
                "-c", "/bin/cat >> setup-notices.jsonl; printf '%s' \"$1\"", "notify",
                json!({"terminalSequence":osc}).to_string()
            ]
        }]}]}
    });
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("PATH", empty_path)
        .env("CLAUDE_CONFIG_DIR", &workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("TERM", "xterm")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--plain",
            "--trust-project-instructions",
            "--settings",
            &settings.to_string(),
        ],
        &[
            ("noa-code> ", "Launch a teammate.\r"),
            (osc, "2\r"),
            ("Fixture turn completed.", ""),
            ("noa-code> ", "/exit\r"),
        ],
        true,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(text(&output).1.contains("Teammate terminal setup"));
    assert_eq!(text(&output).1.matches(osc).count(), 1);
    let event: Value = serde_json::from_str(
        &std::fs::read_to_string(workspace.path("setup-notices.jsonl")).unwrap(),
    )
    .unwrap();
    assert_eq!(event["hook_event_name"], "Notification");
    assert_eq!(event["notification_type"], "agent_needs_input");
    assert_eq!(event["cwd"], json!(workspace.0));
    assert!(
        event["session_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert!(server.requests().iter().any(|request| {
        request
            .to_string()
            .contains("Teammate fixture-reviewer started")
    }));
}

#[test]
fn agents_view_emits_notification_hooks_for_new_activity() {
    check_agents_view_notifications(false);
}

#[test]
fn agents_view_detects_terminal_notifications_inside_tmux() {
    check_agents_view_notifications(true);
}

fn check_agents_view_notifications(in_tmux: bool) {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let sessions = state.path("noa-code/background-sessions");
    let directory = |id: &str, name: &str| {
        let path = sessions.join(id);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)
            .unwrap();
        std::fs::write(
            path.join("job.json"),
            json!({"sessionId":id,"id":&id[..8],"kind":"background","name":name,
                "cwd":workspace.0,"transcript":workspace.path("background.jsonl"),"startedAt":1})
            .to_string(),
        )
        .unwrap();
        path
    };
    let initial = "d1c29b6d-f066-4fcb-a4f1-5939eb7e15ee";
    let current = "aa0cf6ef-5815-432f-a11f-0866356b05ea";
    let failure = "4245e3c8-ec5a-4995-81e2-86d19f7e0670";
    std::fs::write(
        directory(initial, "Already completed").join("exit"),
        "done\n",
    )
    .unwrap();
    let active = directory(current, "In progress");
    let failing = directory(failure, "Failing fixture");
    let lock = |path: &Path| {
        let file = std::fs::File::create(path.join("lock")).unwrap();
        let file = FileLock::exclusive(file).unwrap();
        Some(file)
    };
    let mut active_lock = lock(&active);
    let mut failure_lock = lock(&failing);
    let input_notice = "\x1b]777;notify;Agent view fixture;Needs input\x07";
    let done_notice = "\x1b]777;notify;Agent view fixture;Completion\x07";
    let hook = |kind, marker| {
        json!({"matcher":kind,"hooks":[{"type":"command","command":"/bin/sh","args":[
            "-c", "cat >> observed.jsonl; printf '%s' \"$1\"", "observer",
            json!({"terminalSequence":marker}).to_string()
        ]}]})
    };
    let preferred = if in_tmux {
        "auto"
    } else {
        "notifications_disabled"
    };
    let settings = json!({"preferredNotifChannel":preferred,"hooks":{
        "Notification":[hook("agent_needs_input",input_notice),hook("agent_completed",done_notice)]
    }});
    let approval = active.join("approval-fixture");
    let transcript = workspace.path("background.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("TERM", "xterm")
        .env("TERM_PROGRAM", "ghostty")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .current_dir(&workspace.0);
    if in_tmux {
        let tmux = workspace.path("tmux");
        noa_code_tools::subprocess::write_executable(
            &tmux,
            "#!/bin/sh\n[ \"$#\" -eq 5 ] && [ \"$1 $2 $3 $4\" = 'display-message -p -t %12' ] && [ \"$5\" = '#{allow-passthrough}|#{client_termtype}|#{client_termname}' ] || exit 1\nprintf 'on|ghostty 1.3.2|xterm-256color\\n'\n",
        )
        .unwrap();
        let probe = std::process::Command::new(&tmux)
            .args([
                "display-message",
                "-p",
                "-t",
                "%12",
                "#{allow-passthrough}|#{client_termtype}|#{client_termname}",
            ])
            .output()
            .unwrap();
        assert!(probe.status.success());
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let search = std::iter::once(workspace.0.clone()).chain(std::env::split_paths(&inherited));
        command
            .env("PATH", std::env::join_paths(search).unwrap())
            .env("TERM", "tmux-256color")
            .env("TERM_PROGRAM", "tmux")
            .env("TMUX", "/tmp/noa-tmux-fixture,321,0")
            .env("TMUX_PANE", "%12");
    }
    let mut step = 0;
    let output = drive_terminal(
        command,
        &["agents", "--settings", &settings.to_string()],
        false,
        move |bytes| {
            let marker = ["New task › ", input_notice, done_notice, done_notice]
                .get(step)
                .copied()?;
            let end = terminal_prompt(bytes, marker)?;
            let keys = match step {
                0 => {
                    std::fs::write(
                        &approval,
                        json!({"tool_name":"AskUserQuestion"}).to_string(),
                    )
                    .unwrap();
                    ""
                }
                1 => {
                    std::fs::remove_file(&approval).unwrap();
                    std::fs::write(active.join("activity"), "idle").unwrap();
                    std::fs::write(
                        active.join("last-result.json"),
                        json!({"id":"reply","failed":false,"scheduled":false}).to_string(),
                    )
                    .unwrap();
                    ""
                }
                2 => {
                    std::fs::write(active.join("exit"), "done\n").unwrap();
                    drop(active_lock.take());
                    std::fs::write(failing.join("exit"), "failed\n").unwrap();
                    drop(failure_lock.take());
                    ""
                }
                3 => "\x1b",
                _ => unreachable!(),
            };
            step += 1;
            Some((end, keys.into()))
        },
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let observed: Vec<Value> = std::fs::read_to_string(workspace.path("observed.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(observed.len(), 3, "{observed:?}");
    for (event, (kind, id)) in observed.iter().zip([
        ("agent_needs_input", current),
        ("agent_completed", current),
        ("agent_completed", failure),
    ]) {
        assert_eq!(event["hook_event_name"], "Notification");
        assert_eq!(event["notification_type"], kind);
        assert_eq!(event["session_id"], id);
        assert_eq!(event["cwd"], json!(workspace.0));
        assert_eq!(event["transcript_path"], json!(transcript));
    }
    let terminal = text(&output).1;
    assert_eq!(terminal.matches(input_notice).count(), 1);
    assert_eq!(terminal.matches(done_notice).count(), 2);
    let prefix = "\x1bPtmux;\x1b\x1b]777;notify;noa-code;";
    assert_eq!(
        terminal.matches(prefix).count(),
        if in_tmux { 3 } else { 0 }
    );
    if in_tmux {
        for message in [
            "In progress needs your input",
            "In progress completed",
            "Failing fixture failed",
        ] {
            assert!(terminal.contains(&format!("{prefix}{message}\x07\x1b\\")));
        }
    } else {
        assert!(!terminal.contains("\x1b]777;notify;noa-code;"));
    }
}
