use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::sse_reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::noa_code_on_terminal;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::process::Stdio;

#[test]
fn compaction_restores_the_latest_plan_file_in_the_same_session() {
    for native in [false, true] {
        let workspace = Workspace::new();
        let plans = workspace.path("plans");
        let mut turn = 0;
        let mut plan = None;
        let server = FakeAnthropic::serving_requests(
            if native { 4 } else { 5 },
            move |request| {
                let reply = match turn {
                    0 => {
                        let path = std::fs::read_dir(&plans)
                            .unwrap()
                            .next()
                            .unwrap()
                            .unwrap()
                            .path();
                        let reply = tool_batch([(
                            "write-plan",
                            "write",
                            json!({"path":path,"content":"Draft before rotation."}),
                        )]);
                        plan = Some(path);
                        reply
                    }
                    1 => {
                        let path = plan.as_ref().expect("active plan path");
                        assert_eq!(
                            std::fs::read_to_string(path).unwrap(),
                            "Draft before rotation."
                        );
                        std::fs::write(path, "Revised directly on disk.").unwrap();
                        if native {
                            sse_reply(&[
                                json!({"type":"content_block_start","index":0,"content_block":{"type":"compaction","content":"Work summarized."}}),
                                json!({"type":"content_block_stop","index":0}),
                                json!({"type":"message_delta","delta":{"stop_reason":"compaction"}}),
                                json!({"type":"message_stop"}),
                            ])
                        } else {
                            reply("Initial draft written.", "end_turn")
                        }
                    }
                    2 if !native => {
                        assert!(request["tools"].as_array().unwrap().is_empty());
                        reply("Work summarized.", "end_turn")
                    }
                    _ => reply("Continuing the plan.", "end_turn"),
                };
                turn += 1;
                reply
            },
            || {},
        );
        let output = noa_code_on_terminal(
            &server,
            &[
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--plain",
                "--permission-mode=plan",
                "--tools=Read,Write,ExitPlanMode",
                "--settings",
                r#"{"plansDirectory":"plans"}"#,
            ],
            if native {
                "Prepare the plan.\nCheck it again.\n/exit\n"
            } else {
                "Prepare the plan.\n/compact\nContinue with the plan.\nCheck it again.\n/exit\n"
            },
            None,
            Some(&workspace.0),
        );
        assert!(output.status.success(), "{:?}", text(&output));
        let requests = server.requests();
        assert_eq!(requests.len(), if native { 4 } else { 5 });
        for request in &requests[if native { 2 } else { 3 }..] {
            assert!(request["system"].to_string().contains("<plan_mode>"));
            let context = user_texts(request);
            let plans = context
                .iter()
                .filter(|text| text.starts_with("<compacted_context>\nPlan file "))
                .collect::<Vec<_>>();
            assert_eq!(plans.len(), 1, "{context:?}");
            assert!(plans[0].contains("Revised directly on disk."), "{plans:?}");
            assert!(!plans[0].contains("Draft before rotation."), "{plans:?}");
        }
    }
}

#[test]
fn approved_plans_survive_process_restart_and_compaction() {
    for clear_context in [false, true] {
        let workspace = Workspace::new();
        let plans = workspace.path("plans");
        let journal = workspace.path("approved.jsonl");
        let path = journal.to_str().unwrap();
        let mut turn = 0;
        let server = FakeAnthropic::serving_requests(
            8,
            move |_| {
                let reply = match turn {
                    0 => {
                        let plan = std::fs::read_dir(&plans)
                            .unwrap()
                            .next()
                            .unwrap()
                            .unwrap()
                            .path();
                        tool_batch([(
                            "draft",
                            "write",
                            json!({
                                "path":plan, "content":"First implement the parser, then run its tests."
                            }),
                        )])
                    }
                    1 => tool_batch([("approve", "ExitPlanMode", json!({}))]),
                    2 => reply("Started implementation.", "end_turn"),
                    3 => reply("Implementation history summarized.", "end_turn"),
                    _ => reply("Continuing the implementation.", "end_turn"),
                };
                turn += 1;
                reply
            },
            || {},
        );
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0);
        let settings = json!({
            "plansDirectory":"plans",
            "showClearContextOnPlanAccept":clear_context,
            "permissions":{"disableAutoMode":"disable"},
        })
        .to_string();
        let output = terminal_sequence_with_stdout(
            command,
            &[
                "--plain",
                "--permission-mode=plan",
                "--tools=Read,Write,ExitPlanMode",
                "--settings",
                &settings,
                "--session",
                path,
            ],
            &[
                ("noa-code> ", "Plan the parser work.\n"),
                (
                    "e to edit, or Enter to cancel: ",
                    if clear_context { "1\n" } else { "2\n" },
                ),
                ("noa-code> ", "/exit\n"),
            ],
            true,
        );
        assert!(output.status.success(), "{:?}", text(&output));
        let saved = noa_code_agent::Session::read(&journal).unwrap();
        assert_eq!(
            saved.context.approved_plan.as_deref(),
            Some("First implement the parser, then run its tests.")
        );
        let before = std::fs::read(&journal).unwrap();
        for message in ["/compact", "Continue working."] {
            let output = noa_code(Some(&server), &["-p", "--resume", path, message], "");
            assert!(output.status.success(), "{:?}", text(&output));
        }
        assert!(std::fs::read(&journal).unwrap().starts_with(&before));
        let child = noa_code_command(Some(&server), None)
            .env("XDG_STATE_HOME", &workspace.0)
            .args([
                "-p",
                "--resume",
                path,
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stream = PrintStream::attach(child);
        for message in [
            "/clear",
            "Start a different task.",
            "/compact",
            "Continue the new task.",
        ] {
            stream.send(json!({"type":"user","message":{"role":"user","content":message}}));
            assert_eq!(stream.until("result")["is_error"], false);
        }
        stream.finish();
        let requests = server.requests();
        assert_eq!(requests.len(), 8);
        let request = &requests[4];
        assert!(!request["system"].to_string().contains("<plan_mode>"));
        let context = user_texts(request);
        let plans = context
            .iter()
            .filter(|text| text.starts_with("<compacted_context>\nPlan file "))
            .collect::<Vec<_>>();
        assert_eq!(plans.len(), 1, "{context:?}");
        let plan = plans[0];
        assert!(
            plan.ends_with("First implement the parser, then run its tests.\n</compacted_context>"),
            "{plan}"
        );
        assert!(
            !requests[7]["messages"]
                .to_string()
                .contains("<compacted_context>")
        );
    }
}
