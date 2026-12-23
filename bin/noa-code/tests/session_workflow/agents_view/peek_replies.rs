use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::session_fixtures::wait_for_finished_shell;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};
use std::os::unix::fs::DirBuilderExt;

#[test]
fn agents_view_sends_shell_peek_replies_as_terminal_input() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    let output = terminal_sequence(
        command(),
        &["agents"],
        &[
            (
                "New task › ",
                "!printf 'Shell ready'; IFS= read -r response; printf '\nReceived:%s\n' \"$response\"\r",
            ),
            ("Shell command  ·  ", "\x1b[B\x12"),
            ("Rename › Shell command", "\x15Terminal fixture\r"),
            ("Terminal fixture  ·  ", " "),
            ("Reply › ", "/stop\r"),
            ("Received:/stop", "\x1b"),
            ("New task › ", "\x1b"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let job = wait_for_finished_shell(command);
    assert_eq!(job["kind"], "shell");
    assert_eq!(job["name"], "Terminal fixture");

    let started = command()
        .args(["--bg", "--exec", "--", "sleep 30"])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let stdout = text(&started).0;
    let id = stdout.split_whitespace().last().unwrap();
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let status = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    let jobs: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(jobs[0]["id"], id);
    assert_eq!(jobs[0]["state"], "stopped");
}

#[test]
fn agents_view_peek_fills_a_numbered_choice_and_sends_only_after_enter() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let question = |id, title, first, second| {
        tool_batch([(
            id,
            "AskUserQuestion",
            json!({"questions":[{
                "question":title,"header":"Choice","multiSelect":false,"options":[
                    {"label":first,"description":"First choice"},
                    {"label":second,"description":"Second choice"}
                ]
            }]}),
        )])
    };
    let server = FakeAnthropic::serving(vec![
        question("choice-one", "Which example?", "Main branch", "/stop"),
        question(
            "choice-two",
            "Which summary?",
            "Short summary",
            "Full report",
        ),
        reply("Preview replies received.", "end_turn"),
    ]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .env("NO_COLOR", "1")
            .env("NOA_TEST_TERMINAL_COLUMNS", "100");
        command
    };
    let start = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--tools=AskUserQuestion",
            "Ask two fixture questions.",
        ])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&start);
    assert!(start.status.success(), "{stderr}");
    let id = stdout.split_whitespace().last().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        terminal_sequence(
            command(),
            &["agents", "--trust-project-instructions"],
            &[
                ("New task › ", "\x1b[B "),
                ("2. /stop", "2"),
                ("Reply › /stop", "\r"),
                ("1. Short summary", "1"),
                ("Reply › Short summary", " with examples\r"),
                ("Preview replies received.", "\x1b"),
                ("New task › ", "\x1b"),
            ],
        )
    }));
    let stopped = command().args(["stop", id]).output().unwrap();
    let terminal = result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    assert!(terminal.status.success(), "{}", text(&terminal).1);
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let tool_result = |index: usize, id: &str| {
        requests[index]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| message["content"].as_array().unwrap())
            .find(|block| block["tool_use_id"] == id)
            .unwrap()["content"]
            .as_str()
            .unwrap()
    };
    assert_eq!(
        tool_result(1, "choice-one"),
        "User answers\n- Which example? /stop"
    );
    assert_eq!(
        tool_result(2, "choice-two"),
        "The user responded: Short summary with examples"
    );
}

#[test]
fn agents_view_peek_does_not_send_a_filled_reply_to_a_replacement_question() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "ea675c87-eb97-4fb2-9c65-243ae7e300bb";
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&job)
        .unwrap();
    std::fs::write(
        job.join("job.json"),
        json!({"sessionId":id,"id":&id[..8],"kind":"background",
        "name":"Replacing question","cwd":workspace.0,"startedAt":1})
        .to_string(),
    )
    .unwrap();
    let lock = std::fs::File::create(job.join("lock")).unwrap();
    let _lock = FileLock::exclusive(lock).unwrap();
    for file in ["input", "output", "activity"] {
        std::fs::write(job.join(file), "").unwrap();
    }
    let question = |title: &str, label: &str| {
        json!({"subtype":"can_use_tool","tool_name":"AskUserQuestion",
        "input":{"questions":[{"question":title,"header":"Choice","multiSelect":false,"options":[
            {"label":"Other answer","description":"First choice"},{"label":label,"description":"Second choice"}]}]}})
    };
    std::fs::write(
        job.join("approval-first"),
        question("Original question", "Original answer").to_string(),
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("TERM", "xterm")
        .env("NO_COLOR", "1")
        .env("NOA_TEST_TERMINAL_COLUMNS", "100");
    let active = job.clone();
    let mut step = 0;
    let output = drive_terminal(command, &["agents"], false, move |screen| {
        let (end, keys) = match step {
            0 => (terminal_prompt(screen, "New task › ")?, "\x1b[B "),
            1 => (terminal_prompt(screen, "2. Original answer")?, "2"),
            2 => {
                let end = terminal_prompt(screen, "Reply › Original answer")?;
                assert_eq!(std::fs::read_to_string(active.join("input")).unwrap(), "");
                std::fs::remove_file(active.join("approval-first")).unwrap();
                std::fs::write(
                    active.join("approval-next"),
                    question("Replacement question", "Replacement answer").to_string(),
                )
                .unwrap();
                (end, "")
            }
            3 => (terminal_prompt(screen, "2. Replacement answer")?, "\r"),
            4 => (
                terminal_prompt(
                    screen,
                    "The pending question changed. Review it before answering.",
                )?,
                "\x03\x03",
            ),
            _ => return None,
        };
        step += 1;
        Some((end, keys.into()))
    });
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(std::fs::read_to_string(job.join("input")).unwrap(), "");
}
