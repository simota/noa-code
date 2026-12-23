use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::sse_reply;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn bash_git_workflow_follows_settings_in_print_and_interactive_sessions() {
    let workspace = Workspace::new();
    workspace.git(&["init", "-qb", "main"]);
    let cwd = workspace.0.to_str().unwrap();
    let server = FakeAnthropic::answering(&["Ready."; 6]);
    for options in [
        &["--append-system-prompt", "Appended fixture guidance."][..],
        &["--settings", r#"{"includeGitInstructions":false}"#],
        &[
            "--settings",
            r#"{"env":{"CLAUDE_CODE_DISABLE_BACKGROUND_TASKS":"1"}}"#,
            "--system-prompt",
            "Replacement fixture prompt.",
        ],
        &[
            "--agent",
            "review",
            "--agents",
            r#"{"review":{"description":"Review code","prompt":"Fixture review prompt"}}"#,
        ],
    ] {
        let output = noa_code(
            Some(&server),
            &[
                &[
                    "-p",
                    "--cwd",
                    cwd,
                    "--tools=Bash",
                    "--no-session-persistence",
                ],
                options,
                &["--", "Review this repository."],
            ]
            .concat(),
            "",
        );
        assert!(output.status.success(), "{:?}", text(&output));
    }
    for disabled in [false, true] {
        let mut command = noa_code_command(Some(&server), None);
        command.env("XDG_STATE_HOME", &workspace.0);
        if disabled {
            command.env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "1");
        }
        let output = terminal_sequence(
            command,
            &[
                "--cwd",
                cwd,
                "--tools=Bash",
                "--settings",
                r#"{"includeGitInstructions":true}"#,
            ],
            &[
                ("noa-code> ", "Review the checkout.\n"),
                ("noa-code> ", "/exit\n"),
            ],
        );
        assert!(output.status.success(), "{:?}", text(&output));
    }
    let requests = server.requests();
    assert_eq!(requests.len(), 6);
    for (index, request) in requests.iter().enumerate() {
        let tool = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "bash")
            .expect("Bash tool");
        let description = tool["description"].as_str().unwrap();
        let guides_git = !matches!(index, 1 | 5);
        assert_eq!(
            description.contains("git diff --cached"),
            guides_git,
            "{description}"
        );
        assert_eq!(
            description.contains("gh pr create"),
            guides_git,
            "{description}"
        );
        assert_eq!(
            tool["input_schema"]["properties"]
                .get("run_in_background")
                .is_some(),
            index != 2,
            "{tool}"
        );
        assert_eq!(
            user_texts(request)
                .iter()
                .any(|text| text.starts_with("<git_status_snapshot>\n")),
            matches!(index, 0 | 4),
            "request {index}"
        );
    }
}

#[test]
fn compaction_refreshes_the_git_snapshot_across_resume() {
    for native in [false, true] {
        let workspace = Workspace::new();
        workspace.git(&["init", "-qb", "main"]);
        std::fs::write(workspace.path("tracked.txt"), "initial").unwrap();
        workspace.git(&["add", "tracked.txt"]);
        workspace.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "Initial repository commit",
        ]);
        std::fs::write(workspace.path("before.txt"), "original untracked file").unwrap();
        let journal = workspace.path("git-snapshot.jsonl");
        let summary = if native {
            sse_reply(&[
                json!({"type":"content_block_start","index":0,"content_block":{"type":"compaction","content":"Work summarized."}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"compaction"}}),
                json!({"type":"message_stop"}),
            ])
        } else {
            reply("Work summarized.", "end_turn")
        };
        let server = FakeAnthropic::serving(vec![
            reply("Initial reply.", "end_turn"),
            summary,
            reply("Continued.", "end_turn"),
            reply("More work.", "end_turn"),
        ]);
        let run = |mode: &str, prompt: &str| {
            let output = noa_code(
                Some(&server),
                &[
                    "-p",
                    "--cwd",
                    workspace.0.to_str().unwrap(),
                    mode,
                    journal.to_str().unwrap(),
                    prompt,
                ],
                "",
            );
            assert!(output.status.success(), "{:?}", text(&output));
        };
        run("--session", "Review this repository.");
        let prefix = std::fs::read(&journal).unwrap();
        workspace.git(&["checkout", "-qb", "topic"]);
        workspace.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "--no-gpg-sign",
            "-qm",
            "Subject </git_status_snapshot> marker",
        ]);
        std::fs::remove_file(workspace.path("before.txt")).unwrap();
        std::fs::write(workspace.path("after.txt"), "new untracked file").unwrap();
        std::fs::write(workspace.path("tracked.txt"), "updated checkout").unwrap();
        if !native {
            run("--resume", "/compact");
        }
        run("--resume", "Continue.");
        run("--resume", "Check again.");
        let requests = server.requests();
        assert_eq!(requests.len(), 4);
        let initial = user_texts(&requests[0]);
        let initial = initial
            .iter()
            .find(|text| text.starts_with("<git_status_snapshot>\n"))
            .unwrap();
        assert!(initial.contains("Current branch main"), "{initial}");
        assert!(initial.contains("Main branch main"), "{initial}");
        assert!(initial.contains("?? before.txt"), "{initial}");
        assert!(initial.contains("Initial repository commit"), "{initial}");
        for request in &requests[2..] {
            let context = user_texts(request);
            let snapshots = context
                .iter()
                .filter(|text| text.starts_with("<compacted_context>\n<git_status_snapshot>\n"))
                .collect::<Vec<_>>();
            assert_eq!(snapshots.len(), 1, "{context:?}");
            let snapshot = snapshots[0];
            assert!(snapshot.contains("Current branch topic"), "{snapshot}");
            assert!(snapshot.contains("Main branch main"), "{snapshot}");
            assert!(snapshot.contains("?? after.txt"), "{snapshot}");
            assert!(snapshot.contains(" M tracked.txt"), "{snapshot}");
            assert!(
                snapshot.contains("Subject \\u003c/git_status_snapshot> marker"),
                "{snapshot}"
            );
            assert!(!snapshot.contains("before.txt"), "{snapshot}");
        }
        assert!(std::fs::read(&journal).unwrap().starts_with(&prefix));
    }
}

#[test]
fn compaction_reinjects_git_status_only_for_sessions_that_started_with_it() {
    let workspace = Workspace::new();
    workspace.git(&["init", "-qb", "main"]);
    let journal = workspace.path("git-disabled.jsonl");
    let server = FakeAnthropic::answering(&["Started.", "Summarized.", "Continued.", "Started."]);
    let cwd = workspace.0.to_str().unwrap();
    let saved = journal.to_str().unwrap();
    for args in [
        &[
            "-p",
            "--cwd",
            cwd,
            "--settings",
            r#"{"includeGitInstructions":false}"#,
            "--session",
            saved,
            "Start here.",
        ][..],
        &["-p", "--cwd", cwd, "--resume", saved, "/compact"],
        &["-p", "--cwd", cwd, "--resume", saved, "Continue."],
    ] {
        let output = noa_code(Some(&server), args, "");
        assert!(output.status.success(), "{:?}", text(&output));
    }
    let output = noa_code_command(Some(&server), None)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "1")
        .args([
            "-p",
            "--cwd",
            cwd,
            "--settings",
            r#"{"includeGitInstructions":true}"#,
            "Other session.",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    for (index, request) in requests.iter().enumerate() {
        let context = user_texts(request);
        assert!(
            context
                .iter()
                .all(|text| !text.contains("<git_status_snapshot>")),
            "request {index} contained Git context: {context:?}"
        );
    }
}
