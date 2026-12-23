use crate::support::cli::noa_code;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::sse_reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn compact_instructions_from_trusted_guides_reach_manual_and_native_compaction() {
    for relocate in [false, true] {
        let workspace = Workspace::new();
        std::fs::write(
            workspace.path("CLAUDE.md"),
            concat!(
                "## General\nKeep the ordinary guide in the system prompt.\n\n",
                "```md\n## Compact Instructions\nA fenced example is not a priority.\n```\n\n",
                "## Compact Instructions\nKeep the API decisions and resolved edge cases.\n",
                "### Tests\nPreserve failing test names.\n\n",
                "## Other work\nKeep this outside the summary focus.\n",
            ),
        )
        .unwrap();
        let transcript = workspace.path("compaction.jsonl");
        let server = FakeAnthropic::answering(&["Review completed.", "Conversation summary."]);
        let mut flags = vec![
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--trust-project-instructions",
        ];
        if relocate {
            flags.push("--exclude-dynamic-system-prompt-sections");
        }
        let mut start = flags.clone();
        start.extend(["--session", transcript.to_str().unwrap(), "Review the API."]);
        let output = noa_code(Some(&server), &start, "");
        assert!(output.status.success(), "{}", text(&output).1);
        let before = std::fs::read(&transcript).unwrap();
        flags.extend([
            "--resume",
            transcript.to_str().unwrap(),
            "/compact Prioritize the rollback plan.",
        ]);
        let output = noa_code(Some(&server), &flags, "");
        assert!(output.status.success(), "{}", text(&output).1);
        assert!(std::fs::read(&transcript).unwrap().starts_with(&before));

        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        let native = requests[0]["context_management"]["edits"][0]["instructions"]
            .as_str()
            .expect("trusted guide instructions in the native compaction request");
        let summary: Value = serde_json::from_str(
            requests[1]["messages"][0]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        let manual = summary["focus"].as_str().unwrap();
        for guidance in [native, manual] {
            assert!(
                guidance.contains("Keep the API decisions and resolved edge cases."),
                "{guidance}"
            );
            assert!(
                guidance.contains("Preserve failing test names."),
                "{guidance}"
            );
            assert!(!guidance.contains("A fenced example"), "{guidance}");
            assert!(!guidance.contains("Keep this outside"), "{guidance}");
        }
        assert!(
            manual.ends_with("Prioritize the rollback plan."),
            "{manual}"
        );
    }
}

#[test]
fn compaction_reminds_the_model_about_background_commands_and_subagents() {
    for native in [false, true] {
        let workspace = Workspace::new();
        std::fs::write(
            workspace.path("job.sh"),
            "echo started >> launches; while [ ! -f release ]; do sleep .02; done; echo job-completed",
        )
        .unwrap();
        std::fs::write(
            workspace.path("agent.sh"),
            "while [ ! -f release-agent ]; do sleep .02; done; echo agent-work-completed",
        )
        .unwrap();
        let summary = if native {
            sse_reply(&[
                json!({"type":"content_block_start","index":0,"content_block":{"type":"compaction","content":"Saved summary."}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"compaction"}}),
                json!({"type":"message_stop"}),
            ])
        } else {
            reply("Saved summary.", "end_turn")
        };
        let mut parent = [
            tool_batch([
                (
                    "background-job",
                    "bash",
                    json!({"command":". ./job.sh","run_in_background":true,"timeout":15000}),
                ),
                (
                    "background-review",
                    "Agent",
                    json!({"description":"Review in background","prompt":"Review the fixture","subagent_type":"reviewer","run_in_background":true}),
                ),
            ]),
            reply("The background tasks are running.", "end_turn"),
            summary,
            reply("Continued after compaction.", "end_turn"),
            reply("Checked again.", "end_turn"),
            reply("The command completed.", "end_turn"),
            reply("The subagent completed.", "end_turn"),
        ]
        .into_iter();
        let mut child = [
            tool_batch([(
                "child-job",
                "bash",
                json!({"command":". ./agent.sh","timeout":15000}),
            )]),
            reply("Background review completed.", "end_turn"),
        ]
        .into_iter();
        let is_child =
            |request: &Value| request["system"].to_string().contains("FIXTURE_CHILD_ROLE");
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
        let journal = workspace.path("running.jsonl");
        let mut stream = PrintStream::start_with(
            &workspace,
            &server,
            &[
                "--settings",
                r#"{"permissions":{"allow":["Bash(. ./job.sh)","Bash(. ./agent.sh)"]}}"#,
                "--agents",
                r#"{"reviewer":{"description":"Review a fixture","prompt":"FIXTURE_CHILD_ROLE","tools":["Bash"]}}"#,
                "--session",
                journal.to_str().unwrap(),
            ],
        );
        let send = |stream: &mut PrintStream, text: &str| {
            stream.send(json!({"type":"user","message":{"role":"user","content":text}}));
        };
        send(&mut stream, "Start the background command and review.");
        let mut started = std::collections::BTreeMap::new();
        loop {
            let event = stream.event();
            if event["subtype"] == "task_started" {
                started.insert(
                    event["task_type"].as_str().unwrap().to_owned(),
                    event["task_id"].as_str().unwrap().to_owned(),
                );
            }
            if event["type"] == "result" {
                assert_eq!(event["result"], "The background tasks are running.");
                break;
            }
        }
        assert_eq!(started.len(), 2);
        let prefix = std::fs::read(&journal).unwrap();
        if !native {
            send(&mut stream, "/compact");
            assert_eq!(stream.until("result")["local_command"], "compact");
        }
        send(&mut stream, "Continue after compaction.");
        assert_eq!(
            stream.until("result")["result"],
            "Continued after compaction."
        );
        send(&mut stream, "Check again.");
        assert_eq!(stream.until("result")["result"], "Checked again.");
        std::fs::write(workspace.path("release"), "").unwrap();
        assert_eq!(stream.until("result")["result"], "The command completed.");
        std::fs::write(workspace.path("release-agent"), "").unwrap();
        assert_eq!(stream.until("result")["result"], "The subagent completed.");
        stream.finish();

        let requests = server.requests();
        assert_eq!(requests.len(), 9);
        let requests: Vec<_> = requests
            .iter()
            .filter(|request| !is_child(request))
            .collect();
        assert_eq!(requests.len(), 7);
        for request in &requests[..3] {
            assert!(
                !user_texts(request)
                    .iter()
                    .any(|text| text
                        .starts_with("<compacted_context>\n<running_background_tasks>\n"))
            );
        }
        for request in &requests[3..5] {
            let reminders: Vec<_> = user_texts(request)
                .into_iter()
                .filter(|text| {
                    text.starts_with("<compacted_context>\n<running_background_tasks>\n")
                })
                .collect();
            assert_eq!(reminders.len(), 1, "{:?}", user_texts(request));
            assert!(
                reminders[0].contains(&started["local_bash"])
                    && reminders[0].contains(". ./job.sh")
            );
            assert!(
                reminders[0].contains(&started["local_agent"])
                    && reminders[0].contains("Review in background")
            );
        }
        assert!(
            requests[5]["messages"]
                .to_string()
                .contains("job-completed")
        );
        assert!(
            requests[6]["messages"]
                .to_string()
                .contains("Background review completed.")
        );
        assert_eq!(
            std::fs::read_to_string(workspace.path("launches")).unwrap(),
            "started\n"
        );
        assert!(std::fs::read(&journal).unwrap().starts_with(&prefix));
    }
}
