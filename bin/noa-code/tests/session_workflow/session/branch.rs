use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

#[test]
fn branch_keeps_the_original_resumable_and_records_later_turns_only_in_the_copy() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let server =
        FakeAnthropic::answering(&["Original answer.", "Branch answer.", "Original follow-up."]);
    let run = |args: &[&str], stdin: &str| {
        let output = noa_code_in_state(Some(&server), args, stdin, None, Some(&storage.0));
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stderr}");
        stdout
    };
    let stdout = run(
        &[
            "repl",
            "--plain",
            "--cwd",
            cwd,
            "--name",
            "Original",
            "initial task",
        ],
        "/branch Experiment\nbranch task\n/exit\n",
    );
    assert!(stdout.contains("Switched to branch Experiment"), "{stdout}");
    let transcripts: Vec<_> = std::fs::read_dir(storage.path("noa-code/sessions"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join("interactive.jsonl"))
        .collect();
    assert_eq!(transcripts.len(), 2);
    let source = transcripts
        .iter()
        .find(|path| {
            noa_code_agent::Session::read(path).unwrap().name.as_deref() == Some("Original")
        })
        .unwrap();
    let branch = transcripts.iter().find(|path| *path != source).unwrap();
    let id = |path: &Path| {
        path.parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    assert!(
        stdout.contains(&format!("Switched to branch Experiment ({}).", id(branch))),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("Original session: {}", id(source))),
        "{stdout}"
    );
    assert!(
        std::fs::read(branch)
            .unwrap()
            .starts_with(&std::fs::read(source).unwrap())
    );
    assert_eq!(
        noa_code_agent::Session::read(source)
            .unwrap()
            .completed_report
            .as_deref(),
        Some("Original answer.")
    );
    assert_eq!(
        noa_code_agent::Session::read(branch)
            .unwrap()
            .completed_report
            .as_deref(),
        Some("Branch answer.")
    );
    run(
        &["-p", "--cwd", cwd, "-r", "Original", "original follow-up"],
        "",
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    for (request, task) in [
        (&requests[1], "branch task"),
        (&requests[2], "original follow-up"),
    ] {
        let tasks = user_texts(request);
        assert_eq!(tasks.len(), 2);
        assert!(tasks[0].ends_with("initial task"), "{tasks:?}");
        assert!(tasks[1].ends_with(task), "{tasks:?}");
    }
}

#[test]
fn unnamed_branch_keeps_running_bash_and_subagents_and_records_their_results() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    for (script, name) in [("job.sh", "bash"), ("agent.sh", "agent")] {
        std::fs::write(
            workspace.path(script),
            format!(
                "echo launched >> {name}-launches; while [ ! -f release-{name} ]; do sleep .02; done; echo {name}-finished"
            ),
        )
        .unwrap();
    }
    let mut parent = [
        tool_batch([
            (
                "branch-job",
                "bash",
                json!({"command":". ./job.sh","run_in_background":true,"timeout":15000}),
            ),
            (
                "branch-review",
                "Agent",
                json!({"description":"Review in background","prompt":"Review the fixture","subagent_type":"reviewer","run_in_background":true}),
            ),
        ]),
        reply("The jobs are running.", "end_turn"),
        reply("The shell result arrived.", "end_turn"),
        reply("The review result arrived.", "end_turn"),
    ]
    .into_iter();
    let mut child = [
        tool_batch([(
            "review-job",
            "bash",
            json!({"command":". ./agent.sh","timeout":15000}),
        )]),
        reply("Independent review finished.", "end_turn"),
    ]
    .into_iter();
    let is_child = |request: &Value| request["system"].to_string().contains("BRANCH_REVIEW_ROLE");
    let server = FakeAnthropic::serving_requests(
        parent.len() + child.len(),
        move |request| {
            if is_child(request) {
                child.next().unwrap()
            } else {
                parent.next().unwrap()
            }
        },
        || {},
    );
    let id = "550e8400-e29b-41d4-a716-446655440000";
    let original = storage.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let prefix = workspace.path("source-at-branch");
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("TERM", "xterm")
        .env("XDG_STATE_HOME", &storage.0)
        .env("CLAUDE_CONFIG_DIR", storage.path("config"));
    let bash_launches = workspace.path("bash-launches");
    let agent_launches = workspace.path("agent-launches");
    let release_bash = workspace.path("release-bash");
    let release_agent = workspace.path("release-agent");
    let original_path = original.clone();
    let prefix_path = prefix.clone();
    let first_prompt = format!("Start the two background jobs.\n{}", "x".repeat(120));
    let branch_name = format!("Start the two background jobs. {} (Branch)", "x".repeat(69));
    let mut phase = 0;
    let output = drive_terminal(
        command,
        &[
            "--plain",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--name",
            "Original",
            "--settings",
            r#"{"permissions":{"allow":["Bash(. ./job.sh)","Bash(. ./agent.sh)"]}}"#,
            "--agents",
            r#"{"reviewer":{"description":"Review a fixture","prompt":"BRANCH_REVIEW_ROLE","tools":["Bash"]}}"#,
            &first_prompt,
        ],
        true,
        move |screen| {
            let marker = match phase {
                0 => "The jobs are running.",
                1 => "Original session:",
                2 => "The shell result arrived.",
                3 => "The review result arrived.",
                _ => return None,
            };
            let consumed = terminal_prompt(screen, marker)?;
            let action = match phase {
                0 => {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let ready = || {
                        bash_launches.is_file()
                            && agent_launches.is_file()
                            && noa_code_agent::Session::read(&original_path).is_ok_and(|saved| {
                                saved.completed_report.as_deref() == Some("The jobs are running.")
                            })
                    };
                    while !ready() && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    assert!(
                        ready(),
                        "both jobs must be running in the saved conversation"
                    );
                    std::fs::copy(&original_path, &prefix_path).unwrap();
                    "/branch\r"
                }
                1 => {
                    std::fs::write(&release_bash, "").unwrap();
                    ""
                }
                2 => {
                    std::fs::write(&release_agent, "").unwrap();
                    ""
                }
                _ => "/exit\r",
            };
            phase += 1;
            Some((consumed, action.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains(&format!("Switched to branch {branch_name}")),
        "{screen}"
    );
    assert!(
        screen.contains(&format!("Original session: {id}")),
        "{screen}"
    );
    for script in ["bash", "agent"] {
        assert_eq!(
            std::fs::read_to_string(workspace.path(&format!("{script}-launches"))).unwrap(),
            "launched\n"
        );
    }
    let directory = storage.path("noa-code/sessions");
    let mut transcripts = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path().join("interactive.jsonl"));
    let branch = transcripts.find(|path| path != &original).unwrap();
    let prefix = std::fs::read(prefix).unwrap();
    assert_eq!(std::fs::read(&original).unwrap(), prefix);
    assert_eq!(
        noa_code_agent::Session::read(&branch)
            .unwrap()
            .name
            .as_deref(),
        Some(branch_name.as_str())
    );
    let records = std::fs::read_to_string(branch).unwrap();
    assert!(records.as_bytes().starts_with(&prefix));
    assert!(records.contains("bash-finished"));
    assert!(records.contains("Independent review finished."));
    let requests = server.requests();
    let parent: Vec<_> = requests
        .iter()
        .filter(|request| !is_child(request))
        .collect();
    assert_eq!(parent.len(), 4);
    assert!(parent[2]["messages"].to_string().contains("bash-finished"));
    assert!(
        parent[3]["messages"]
            .to_string()
            .contains("Independent review finished.")
    );
}

#[test]
fn branch_in_print_mode_returns_a_local_result_without_starting_a_model_request() {
    let output = noa_code(
        None,
        &["-p", "--output-format", "json", "/branch Experiment"],
        "",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(result["num_turns"], 0);
    assert!(result["stop_reason"].is_null());
    assert_eq!(
        result["result"],
        "/branch isn't available in this environment."
    );
}
