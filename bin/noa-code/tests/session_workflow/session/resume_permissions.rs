use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::session_fixtures::saved_plan_session;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn resumed_print_plan_waits_for_sdk_approval_of_the_current_draft() {
    let draft = "# Parser plan\nRun the parser tests first.\n";
    for decision in ["approve", "accept edits", "deny", "changed"] {
        let workspace = Workspace::new();
        let path = saved_plan_session(&workspace, draft);
        let old = std::fs::read(&path).unwrap();
        let server = FakeAnthropic::serving(vec![
            tool_batch([("review", "ExitPlanMode", json!({"plan":"not the draft"}))]),
            reply("Plan decision received.", "end_turn"),
        ]);
        let mut stream = PrintStream::start_with(
            &workspace,
            &server,
            &[
                "--resume",
                path.to_str().unwrap(),
                "--permission-prompt-tool",
                "stdio",
                "--tools=Read,ExitPlanMode",
                "--settings",
                r#"{"plansDirectory":"plans","permissions":{"allow":["ExitPlanMode"]}}"#,
            ],
        );
        stream.send(stream_user(
            "550e8400-e29b-41d4-a716-446655440043",
            json!("Submit the current plan."),
        ));
        let init = stream.until("system");
        assert_eq!(init["subtype"], "init", "{init}");
        assert_eq!(init["permissionMode"], "plan");
        let approval = stream.until("control_request");
        assert_eq!(approval["request"]["subtype"], "can_use_tool", "{approval}");
        assert_eq!(approval["request"]["tool_name"], "ExitPlanMode");
        assert_eq!(approval["request"]["tool_use_id"], "review");
        assert_eq!(approval["request"]["input"]["plan"], draft);
        assert_eq!(
            noa_code_agent::Session::read(&path)
                .unwrap()
                .config
                .permissions,
            "plan"
        );
        let answer = if decision == "deny" {
            json!({"behavior":"deny","message":"Use a different test plan."})
        } else if decision == "accept edits" {
            json!({"behavior":"allow","updatedPermissions":[
                {"type":"setMode","mode":"acceptEdits","destination":"session"}
            ]})
        } else {
            if decision == "changed" {
                let file = std::fs::read_dir(workspace.path("plans"))
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path();
                std::fs::write(file, "# Changed after the approval request\n").unwrap();
            }
            json!({"behavior":"allow","updatedInput":approval["request"]["input"]})
        };
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":approval["request_id"],"response":answer
        }}));
        assert_eq!(stream.until("result")["result"], "Plan decision received.");
        stream.finish();
        assert!(std::fs::read(&path).unwrap().starts_with(&old));
        let saved = noa_code_agent::Session::read(&path).unwrap();
        let approved = matches!(decision, "approve" | "accept edits");
        assert_eq!(
            saved.context.approved_plan.as_deref(),
            approved.then_some(draft)
        );
        let requests = server.requests();
        assert!(
            requests[0]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "ExitPlanMode")
        );
        let tool_output = requests[1]["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_array()
            .unwrap()
            .iter()
            .find(|block| block["tool_use_id"] == "review")
            .unwrap();
        let expected = match decision {
            "approve" => "The user approved this plan.",
            "accept edits" => "Continue in acceptEdits mode",
            "deny" => "Use a different test plan.",
            _ => "The plan changed during review.",
        };
        assert!(
            tool_output["content"].as_str().unwrap().contains(expected),
            "{tool_output}"
        );
        assert_eq!(tool_output["is_error"] == true, !approved);
        assert_eq!(
            saved.config.permissions,
            match decision {
                "approve" => "default",
                "accept edits" => "acceptEdits",
                _ => "plan",
            }
        );
    }
}

#[test]
fn resume_permission_modes_distinguish_direct_and_picker_launches() {
    let storage = Workspace::new();
    let workspace = Workspace::new();
    let worker = "550e8400-e29b-41d4-a716-446655440050";
    let server = FakeAnthropic::answering(&["Finished."; 6]);
    let path = storage.path(&format!("noa-code/sessions/{worker}/interactive.jsonl"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let seed = |mode: &str| {
        if path.exists() {
            std::fs::remove_file(&path).unwrap();
        }
        drop(
            noa_code_agent::Session::create(
                &path,
                noa_code_agent::SessionConfig {
                    cwd: workspace.0.clone(),
                    provider: "anthropic".into(),
                    model: "claude-opus-4-6".into(),
                    effort: "low".into(),
                    permissions: mode.into(),
                    compaction: true,
                    system: "Use the fixture.".into(),
                    agent: None,
                },
            )
            .unwrap(),
        );
    };
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &storage.0)
            .env("TERM", "xterm");
        command
    };
    let saved = || {
        noa_code_agent::Session::read(&path)
            .unwrap()
            .config
            .permissions
    };
    seed("acceptEdits");
    let direct = command()
        .args(["--plain", "--resume", worker, "Continue directly."])
        .output()
        .unwrap();
    assert!(direct.status.success(), "{:?}", text(&direct));
    assert_eq!(saved(), "acceptEdits");
    seed("bypassPermissions");
    let direct = command()
        .args([
            "--plain",
            "--resume",
            worker,
            "Continue with ordinary approvals.",
        ])
        .output()
        .unwrap();
    assert!(direct.status.success(), "{:?}", text(&direct));
    assert_eq!(saved(), "workspace-write");
    for (before, expected) in [("acceptEdits", "workspace-write"), ("plan", "plan")] {
        seed(before);
        let output = terminal_sequence(
            command(),
            &["--plain", "--resume", "--", "Continue from the picker."],
            &[
                ("Choose a session number", "1\n"),
                ("noa-code> ", "/exit\n"),
            ],
        );
        assert!(output.status.success(), "{:?}", text(&output));
        assert_eq!(saved(), expected, "saved mode {before}");
    }
    for (before, expected) in [("dontAsk", "acceptEdits"), ("plan", "plan")] {
        seed(before);
        let resumed = format!("/resume {worker}\n");
        let output = terminal_sequence(
            command(),
            &["--plain", "--permission-mode", "default"],
            &[
                ("noa-code> ", "/permissions acceptEdits\n"),
                ("noa-code> ", &resumed),
                ("noa-code> ", "Continue from the active session.\n"),
                ("noa-code> ", "/exit\n"),
            ],
        );
        assert!(output.status.success(), "{:?}", text(&output));
        assert_eq!(
            saved(),
            expected,
            "switched to a session ending in {before}"
        );
    }
    assert_eq!(server.requests().len(), 6);
}

#[test]
fn revisiting_a_session_keeps_the_current_permission_mode() {
    let server = FakeAnthropic::answering(&[]);
    for leave in ["resume", "clear", "branch", "cd"] {
        let workspace = Workspace::new();
        let destination = workspace.path("other");
        std::fs::create_dir(&destination).unwrap();
        let previous = saved_plan_session(&workspace, "# Previous plan\n");
        let resume = format!("/resume {}\n", previous.display());
        let before = std::fs::read(&previous).unwrap();
        let change = match leave {
            "resume" | "cd" => {
                let next = workspace.path("second.jsonl");
                let mut config = noa_code_agent::Session::read(&previous).unwrap().config;
                config.permissions = "default".into();
                drop(noa_code_agent::Session::create(&next, config).unwrap());
                format!("/resume {}\n", next.display())
            }
            "clear" => "/clear\n".into(),
            _ => "/branch Another conversation\n".into(),
        };
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("TERM", "xterm");
        let cd = format!("/cd {}\n", destination.display());
        let mut steps = vec![
            ("noa-code> ", change.as_str()),
            ("noa-code> ", "/permissions acceptEdits\n"),
        ];
        if leave == "cd" {
            steps.extend([
                ("noa-code> ", cd.as_str()),
                ("Type yes to confirm: ", "yes\n"),
            ]);
        }
        steps.extend([("noa-code> ", resume.as_str()), ("noa-code> ", "/exit\n")]);
        let output = terminal_sequence(
            command,
            &[
                "--plain",
                "--resume",
                previous.to_str().unwrap(),
                "--settings",
                r#"{"plansDirectory":"plans"}"#,
            ],
            &steps,
        );
        assert!(output.status.success(), "{leave}: {:?}", text(&output));
        let restored = noa_code_agent::Session::read(&previous).unwrap();
        assert_eq!(restored.config.permissions, "acceptEdits", "after {leave}");
        assert!(std::fs::read(&previous).unwrap().starts_with(&before));
        if leave == "cd" {
            let moved = noa_code_agent::Session::read(&workspace.path("second.jsonl")).unwrap();
            assert_eq!(moved.config.cwd, destination);
        }
    }
}
