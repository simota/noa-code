use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::renderer_fixtures::transcript_row;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

#[test]
fn fullscreen_tool_disclosure_expands_and_collapses_the_paired_result() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer.");
    let config = noa_code_agent::Session::read(&path).unwrap().config;
    let path = state.path("tool-disclosure.jsonl");
    drop(noa_code_agent::Session::create(&path, config).unwrap());
    let body = (0..45)
        .map(|number| format!("tool-disclosure-line-{number:02}\n"))
        .collect::<String>();
    let mut journal = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    for event in [
        json!({"message":{"role":"user","blocks":[{"type":"text","text":"Show me the results"}]}}),
        json!({"message":{"role":"assistant","blocks":[
            {"type":"call","id":"long-disclosure","name":"fixture-long","input":{"path":"sample"}},
            {"type":"call","id":"short-disclosure","name":"fixture-short","input":{}}
        ]},"stop":"tool_use","tracked_tool_batch":true}),
        json!({"tool_dispatch":[0,1]}),
        json!({"tool_result":{"index":0,"content":body,"error":false}}),
        json!({"tool_result":{"index":1,"content":"Short result.","error":false}}),
        json!({"tool_results_complete":true}),
        json!({"message":{"role":"assistant","blocks":[{"type":"text","text":"Fixture results complete."}]},"stop":"end_turn"}),
    ] {
        writeln!(journal, "{event}").unwrap();
    }
    let before = std::fs::read(&path).unwrap();
    let mut step = 0;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        true,
        move |screen| {
            let (marker, keys) = match step {
                0 => ("Fullscreen ·", "\x1b[1;5H".to_owned()),
                1 => {
                    let marker = "[+] fixture-long · result";
                    let finish = terminal_prompt(screen, marker)?;
                    let row = transcript_row(&screen[..finish], marker)?;
                    (marker, format!("\x1b[<0;2;{row}M\x1b[<0;2;{row}m"))
                }
                2 => ("[−] fixture-long · result", "\x1b[1;5F".into()),
                3 => ("tool-disclosure-line-44", "\x1b[1;5H".into()),
                4 => {
                    let marker = "[−] Tool · fixture-long";
                    let finish = terminal_prompt(screen, marker)?;
                    let row = transcript_row(&screen[..finish], marker)?;
                    (marker, format!("\x1b[<0;2;{row}M\x1b[<0;2;{row}m"))
                }
                5 => ("[+] Tool · fixture-long", "\x1b[1;5F".into()),
                6 => ("Short result.", "\x0f".into()),
                7 => {
                    let end = terminal_prompt(screen, "/ search")?;
                    step += 1;
                    return Some((end, "g".into()));
                }
                8 => {
                    let end = terminal_prompt(screen, "/ search")?;
                    let frame = String::from_utf8_lossy(&screen[..end]);
                    let (_, body) = frame.rsplit_once("Conversation ·")?;
                    let row = body
                        .split("\r\n")
                        .position(|line| line.contains("[+] fixture-long · result"))?
                        + 1;
                    step += 1;
                    return Some((end, format!("\x1b[<0;2;{row}M\x1b[<0;2;{row}m")));
                }
                9 => {
                    let expanded = terminal_prompt(screen, "[−] fixture-long · result")?;
                    let end = expanded + terminal_prompt(&screen[expanded..], "/ search")?;
                    step += 1;
                    return Some((end, "G".into()));
                }
                10 => {
                    let tail = terminal_prompt(screen, "tool-disclosure-line-44")?;
                    let end = tail + terminal_prompt(&screen[tail..], "/ search")?;
                    step += 1;
                    return Some((end, "q".into()));
                }
                11 => ("Fullscreen ·", "/exit\r".into()),
                _ => return None,
            };
            let start = terminal_prompt(screen, marker)?;
            let end = start + terminal_prompt(&screen[start..], "Enter send")?;
            step += 1;
            Some((end, keys))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let (chat, transcript) = screen.split_once("Conversation ·").unwrap();
    let expanded = chat
        .find("tool-disclosure-line-44")
        .expect("full tool output");
    assert!(
        chat[..expanded].contains("[−] fixture-long · result"),
        "{screen}"
    );
    let collapsed = chat[expanded..].find("[+] Tool · fixture-long").unwrap() + expanded;
    assert!(
        !chat[collapsed..].contains("tool-disclosure-line-44"),
        "{screen}"
    );
    assert!(!screen.contains("[+] Tool · fixture-short"), "{screen}");
    assert!(
        transcript.contains("tool-disclosure-line-44"),
        "{transcript}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn fullscreen_agent_message_disclosure_toggles_live_and_after_resume() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "cab02347-457e-4115-9b5b-6df61940ee30";
    let server = FakeAnthropic::answering(&["Ready to receive mail.", "Mail received."]);
    let mut command = diff_panel_command(&workspace, &state);
    command
        .env("ANTHROPIC_BASE_URL", &server.base)
        .env("NO_COLOR", "1")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
    let inbox = state.path("teams/session-cab02347/inboxes");
    let mut step = 0;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--session-id",
            id,
            "--settings",
            r#"{"env":{"CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS":"1"}}"#,
        ],
        true,
        move |screen| {
            let (end, keys) = match step {
                0 => (
                    terminal_prompt(screen, "Enter send")?,
                    "Wait for the review.\r".into(),
                ),
                1 => {
                    let answer = terminal_prompt(screen, "Ready to receive mail.")?;
                    let end = answer + terminal_prompt(&screen[answer..], "Enter send")?;
                    std::fs::DirBuilder::new()
                        .mode(0o700)
                        .create(&inbox)
                        .unwrap();
                    let incoming = inbox.join("incoming");
                    let mut file = std::fs::File::options()
                        .create_new(true)
                        .write(true)
                        .mode(0o600)
                        .open(&incoming)
                        .unwrap();
                    writeln!(
                        file,
                        "{}",
                        json!([{
                            "id":"cab02347-457e-4115-9b5b-6df61940ee31",
                            "from":"fixture-reviewer",
                            "text":"Check <patch> & two lines.\nReview detail.",
                            "timestamp":1,
                            "read":false
                        }])
                    )
                    .unwrap();
                    std::fs::rename(incoming, inbox.join("team-lead.json")).unwrap();
                    (end, String::new())
                }
                2 => {
                    let answer = terminal_prompt(screen, "Mail received.")?;
                    let end = answer + terminal_prompt(&screen[answer..], "Enter send")?;
                    let row = transcript_row(&screen[..end], "[+] Message from @fixture-reviewer")?;
                    (end, format!("\x1b[<0;2;{row}M\x1b[<0;2;{row}m"))
                }
                3 => {
                    let detail = terminal_prompt(screen, "Review detail.")?;
                    let end = detail + terminal_prompt(&screen[detail..], "Enter send")?;
                    let row = transcript_row(&screen[..end], "[−] Message from @fixture-reviewer")?;
                    (end, format!("\x1b[<0;2;{row}M\x1b[<0;2;{row}m"))
                }
                4 => {
                    let collapsed = terminal_prompt(screen, "[+] Message from @fixture-reviewer")?;
                    let end = collapsed + terminal_prompt(&screen[collapsed..], "Enter send")?;
                    (end, "/exit\r".into())
                }
                _ => return None,
            };
            step += 1;
            Some((end, keys))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let (before, expanded) = screen
        .split_once("[−] Message from @fixture-reviewer")
        .expect("expanded incoming agent message in live conversation");
    let (expanded, collapsed) = expanded
        .split_once("[+] Message from @fixture-reviewer")
        .unwrap();
    assert!(
        before.contains("[+] Message from @fixture-reviewer"),
        "{before}"
    );
    assert!(!before.contains("Review detail."), "{before}");
    assert!(
        expanded.contains("Check <patch> & two lines."),
        "{expanded}"
    );
    assert!(expanded.contains("Review detail."), "{expanded}");
    assert!(!collapsed.contains("Review detail."), "{collapsed}");
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[1]
            .to_string()
            .contains("Check &lt;patch&gt; &amp; two lines.")
    );

    let mut command = diff_panel_command(&workspace, &state);
    command
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
    let output = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions", "--resume", id],
        &[("Enter send", "/exit\r")],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("[+] Message from @fixture-reviewer"),
        "{screen}"
    );
    assert!(!screen.contains("Review detail."), "{screen}");

    let mut command = diff_panel_command(&workspace, &state);
    command.env("CLAUDE_CODE_DISABLE_MOUSE_CLICKS", "1");
    let output = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions", "--resume", id],
        &[("Enter send", "/exit\r")],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Check <patch> & two lines."), "{screen}");
    assert!(screen.contains("Review detail."), "{screen}");
    assert!(
        !screen.contains("[+] Message from @fixture-reviewer"),
        "{screen}"
    );
}

#[test]
fn fullscreen_running_shell_output_expands_and_stays_open_when_the_command_finishes() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let release = workspace.path("finish-live-shell");
    let mut command = diff_panel_command(&workspace, &state);
    command
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
    let mut step = 0;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            r#"{"respondToBashCommands":false}"#,
        ],
        true,
        move |screen| {
            let (end, keys) = match step {
                0 => (
                    terminal_prompt(screen, "Enter send")?,
                    "!\x1b[200~printf 'live-fold-row-%02d\\n' $(seq 0 49); while [ ! -e finish-live-shell ]; do sleep 0.02; done; printf 'live-shell-%s\\n' finished\x1b[201~\r".to_owned(),
                ),
                1 => {
                    let tail = terminal_prompt(screen, "live-fold-row-49")?;
                    let end = tail + terminal_prompt(&screen[tail..], "Ctrl+C interrupt")?;
                    let row = transcript_row(&screen[..end], "[+] Shell running")?;
                    (end, format!("\x1b[<0;2;{row}M\x1b[<0;2;{row}m"))
                }
                2 => {
                    let first = terminal_prompt(screen, "live-fold-row-00")?;
                    let end = first + terminal_prompt(&screen[first..], "Ctrl+C interrupt")?;
                    std::fs::write(&release, "").unwrap();
                    (end, String::new())
                }
                3 => {
                    let start = terminal_prompt(screen, "[−] Shell output")?;
                    let end = start + terminal_prompt(&screen[start..], "Enter send")?;
                    (end, "\x1b[1;5F".into())
                }
                4 => {
                    let start = terminal_prompt(screen, "live-shell-finished")?;
                    let end = start + terminal_prompt(&screen[start..], "Enter send")?;
                    (end, "/exit\r".into())
                }
                _ => return None,
            };
            step += 1;
            Some((end, keys))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let (_, after_expanding) = screen
        .split_once("[−] Shell running")
        .expect("expanded live shell output");
    let (while_running, completed) = after_expanding
        .split_once("[−] Shell output")
        .expect("expanded completed shell output");
    assert!(
        while_running.contains("live-fold-row-00"),
        "{while_running}"
    );
    assert!(completed.contains("live-shell-finished"), "{completed}");
}

#[test]
fn fullscreen_interrupting_the_running_shell_keeps_output_in_history() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = diff_panel_command(&workspace, &state);
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            r#"{"respondToBashCommands":false}"#,
        ],
        &[
            (
                "Enter send",
                "!printf 'interrupted-live-%s\\n' fixture; sleep 30\r",
            ),
            ("interrupted-live-fixture", ""),
            ("Ctrl+C interrupt", "\x03"),
            ("Shell command interrupted.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let (_, saved) = screen
        .split_once("Shell output")
        .expect("saved shell output");
    assert!(saved.contains("interrupted-live-fixture"), "{saved}");
    assert!(saved.contains("Shell command interrupted."), "{saved}");
}

#[test]
fn fullscreen_shell_disclosure_reveals_the_saved_tail() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let mut command = diff_panel_command(&workspace, &state);
    command
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
    let mut step = 0;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            r#"{"respondToBashCommands":false}"#,
        ],
        true,
        move |screen| {
            let (marker, keys) = match step {
                0 => (
                    "Fullscreen ·",
                    "!printf 'shell-fold-line-%02d\\n' $(seq 0 44)\r".to_owned(),
                ),
                1 => ("40 of 45 lines shown", "\x1b[1;5H".into()),
                2 => {
                    let marker = "[+] Shell output";
                    let end = terminal_prompt(screen, marker)?;
                    let row = transcript_row(&screen[..end], marker)?;
                    (marker, format!("\x1b[<0;2;{row}M\x1b[<0;2;{row}m"))
                }
                3 => ("[−] Shell output", "\x1b[1;5F".into()),
                4 => ("shell-fold-line-44", "\x1b[1;5H".into()),
                5 => {
                    let marker = "[−] You";
                    let end = terminal_prompt(screen, marker)?;
                    let row = transcript_row(&screen[..end], marker)?;
                    (marker, format!("\x1b[<0;2;{row}M\x1b[<0;2;{row}m"))
                }
                6 => ("[+] Shell output", "/exit\r".into()),
                _ => return None,
            };
            let start = terminal_prompt(screen, marker)?;
            let end = start + terminal_prompt(&screen[start..], "Enter send")?;
            step += 1;
            Some((end, keys))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let (_, after_expanding) = screen.split_once("[−] Shell output").unwrap();
    let (expanded, collapsed) = after_expanding.split_once("[+] Shell output").unwrap();
    assert!(expanded.contains("shell-fold-line-44"), "{expanded}");
    assert!(!collapsed.contains("shell-fold-line-44"), "{collapsed}");
}
