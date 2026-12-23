use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::workspace::Workspace;

#[test]
fn replacement_and_appendix_are_saved_as_the_system_prompt_used_on_resume() {
    let workspace = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let base = workspace.path("base.txt");
    let appendix = workspace.path("appendix.txt");
    let session = workspace.path("session.jsonl");
    std::fs::write(&base, "Custom instructions.").unwrap();
    std::fs::write(&appendix, "Respond in Japanese.").unwrap();
    let server = FakeAnthropic::answering(&["First answer.", "Second answer."]);
    let first = noa_code(
        Some(&server),
        &[
            "--print",
            "--cwd",
            cwd,
            "--session",
            session.to_str().unwrap(),
            "--system-prompt",
            "Use simple words.",
            "--append-system-prompt",
            "Use Markdown.",
            "--system-prompt-file",
            base.to_str().unwrap(),
            "--append-system-prompt-file",
            appendix.to_str().unwrap(),
            "first question",
        ],
        "",
    );
    assert!(first.status.success(), "{}", text(&first).1);
    let second = noa_code(
        Some(&server),
        &[
            "--print",
            "--resume",
            session.to_str().unwrap(),
            "--system-prompt",
            "Different instructions.",
            "second question",
        ],
        "",
    );
    assert!(second.status.success(), "{}", text(&second).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(
            request["system"][0]["text"],
            "Custom instructions.\n\nUse simple words.\n\nRespond in Japanese.\n\nUse Markdown."
        );
    }
}

#[test]
fn system_prompt_file_boundary_keeps_the_shared_cache_block_across_requests() {
    let workspace = Workspace::new();
    let prompt = workspace.path("prompt.txt");
    let server = FakeAnthropic::answering(&["first", "second"]);
    for ticket in ["ticket one", "ticket two"] {
        std::fs::write(
            &prompt,
            format!("Shared instructions.\n__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__\n{ticket}"),
        )
        .unwrap();
        let output = noa_code_command(Some(&server), None)
            .current_dir(&workspace.0)
            .args([
                "-p",
                "Read the ticket",
                "--no-session-persistence",
                "--system-prompt-file",
            ])
            .arg(&prompt)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
    }
    let requests = server.requests();
    assert_eq!(requests[0]["system"][0], requests[1]["system"][0]);
    assert_eq!(requests[0]["system"][0]["text"], "Shared instructions.");
    for (request, ticket) in requests.iter().zip(["ticket one", "ticket two"]) {
        assert_eq!(request["system"].as_array().unwrap().len(), 2);
        assert_eq!(request["system"][1]["text"], ticket);
        for block in request["system"].as_array().unwrap() {
            assert_eq!(block["cache_control"]["type"], "ephemeral");
        }
    }
}

#[test]
fn exec_reads_a_multiline_task_from_standard_input() {
    let workspace = Workspace::new();
    let dir = workspace.path("");
    let server = FakeAnthropic::answering(&["Read it."]);
    let args = [
        "exec",
        "--cwd",
        dir.to_str().unwrap(),
        "--permissions",
        "read-only",
        "--task-file",
        "-",
    ];
    let output = noa_code(Some(&server), &args, "Explain this log\nerror[E0425]\n");
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("Read it."));
    let sent = user_texts(&server.requests()[0]);
    assert!(
        sent[0].ends_with("Explain this log\nerror[E0425]\n"),
        "{sent:?}"
    );

    let empty = noa_code(Some(&server), &args, "  \n");
    assert!(!empty.status.success());
    assert!(text(&empty).1.contains("task file is empty"));
}
