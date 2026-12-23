use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::sse_reply;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::process::Stdio;

#[test]
fn print_outputs_only_the_final_response() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        reply("Intermediate response.", "compaction"),
        reply("Final response.", "end_turn"),
    ]);
    let output = noa_code(
        Some(&server),
        &["-p", "--cwd", workspace.0.to_str().unwrap(), "question"],
        "",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stdout, "Final response.\n");
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn print_rejects_piped_input_larger_than_ten_mebibytes() {
    let oversized = "x".repeat(10 * 1024 * 1024 + 1);
    let output = noa_code(None, &["--print", "question"], &oversized);
    let (stdout, stderr) = text(&output);
    assert!(!output.status.success());
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("standard input exceeds 10 MiB"), "{stderr}");
}

#[test]
fn appending_a_system_prompt_preserves_the_default_instructions() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["Answer."]);
    let output = noa_code(
        Some(&server),
        &[
            "--print",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--append-system-prompt",
            "Use concise answers.",
            "question",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(
        requests[0]["system"][0]["text"],
        format!(
            "{}\n\nUse concise answers.",
            noa_code_agent::SIMPLE_HARNESS_PROMPT
        )
    );
}

#[test]
fn exclude_dynamic_system_prompt_sections_share_the_preset_and_keep_sent_history() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let saved = workspace.path("session.jsonl");
    let server = FakeAnthropic::answering(&["First.", "Another workspace.", "Resumed.", "Custom."]);
    let command = |name: &str| {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(workspace.path(name))
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .args([
                "-p", "--trust-project-instructions", "--append-system-prompt", "Shared instructions.",
                "--settings", &json!({"autoMemoryEnabled":true,"autoMemoryDirectory":workspace.path(name).join("memory")}).to_string(),
            ])
            .stdin(Stdio::null());
        command
    };
    for name in ["one", "two"] {
        let directory = workspace.path(name);
        std::fs::create_dir_all(directory.join("memory")).unwrap();
        std::fs::write(
            directory.join("CLAUDE.md"),
            format!("Guide for workspace {name}."),
        )
        .unwrap();
        std::fs::write(
            directory.join("memory/MEMORY.md"),
            format!("Memory for workspace {name}."),
        )
        .unwrap();
        let mut start = command(name);
        start.arg("--exclude-dynamic-system-prompt-sections");
        if name == "one" {
            start.arg("--session").arg(&saved);
        } else {
            start.arg("--no-session-persistence");
        }
        let output = start.arg("Review the workspace.").output().unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
    }
    std::fs::write(workspace.path("one/memory/MEMORY.md"), "Updated memory.").unwrap();
    let resumed = command("one")
        .arg("--resume")
        .arg(&saved)
        .arg("Continue the review.")
        .output()
        .unwrap();
    assert!(resumed.status.success(), "{}", text(&resumed).1);
    let before = std::fs::read(&saved).unwrap();
    let denied = command("one")
        .arg("--resume")
        .arg(&saved)
        .args(["--setting-sources", "", "Continue without guides."])
        .output()
        .unwrap();
    assert!(!denied.status.success());
    assert!(text(&denied).1.contains("use --handoff"));
    assert_eq!(std::fs::read(&saved).unwrap(), before);
    let custom = command("one")
        .args([
            "--exclude-dynamic-system-prompt-sections",
            "--no-session-persistence",
            "--system-prompt",
            "Custom base",
            "Review with custom instructions.",
        ])
        .output()
        .unwrap();
    assert!(custom.status.success(), "{}", text(&custom).1);

    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    for (index, name) in [(0, "one"), (1, "two")] {
        assert_eq!(
            requests[index]["system"][0]["text"],
            format!(
                "{}\n\nShared instructions.",
                noa_code_agent::SIMPLE_HARNESS_PROMPT
            )
        );
        let prompt = requests[index]["messages"][0]["content"].to_string();
        for section in [
            format!("Guide for workspace {name}."),
            format!("Memory for workspace {name}."),
            workspace.path(name).join("memory").display().to_string(),
            "Review the workspace.".into(),
        ] {
            assert!(prompt.contains(&section), "{section}: {prompt}");
        }
    }
    assert_eq!(requests[2]["system"], requests[0]["system"]);
    assert_eq!(requests[2]["messages"][0], requests[0]["messages"][0]);
    let current =
        requests[2]["messages"].as_array().unwrap().last().unwrap()["content"].to_string();
    assert!(current.contains("Updated memory.") && current.contains("Continue the review."));
    let custom_system = requests[3]["system"][0]["text"].as_str().unwrap();
    assert!(custom_system.starts_with("Custom base"));
    assert!(custom_system.contains("Guide for workspace one."));
    assert!(!custom_system.contains("Updated memory."));
    assert!(
        requests[3]["system"][1]["text"]
            .as_str()
            .unwrap()
            .contains("Updated memory.")
    );
}

#[test]
fn exclude_dynamic_system_prompt_sections_restore_context_after_provider_compaction() {
    let workspace = Workspace::new();
    std::fs::write(
        workspace.path("CLAUDE.md"),
        "Workspace rules for the compacted turn.",
    )
    .unwrap();
    let server = FakeAnthropic::serving(vec![
        sse_reply(&[
            json!({"type":"message_start","message":{"usage":{"input_tokens":20000}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"compaction","content":"Saved summary."}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"compaction"}}),
            json!({"type":"message_stop"}),
        ]),
        reply("Finished the review.", "end_turn"),
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--trust-project-instructions",
            "--exclude-dynamic-system-prompt-sections",
            "Review the workspace.",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["system"], requests[1]["system"]);
    assert_eq!(requests[0]["messages"][0], requests[1]["messages"][0]);
    assert_eq!(
        requests[1]["messages"][1]["content"][0]["type"],
        "compaction"
    );
    assert_eq!(requests[1]["messages"][2]["role"], "user");
    assert!(
        requests[1]["messages"][2]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Workspace rules for the compacted turn.")
    );
}
