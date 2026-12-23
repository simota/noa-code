use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::reply_with_usage;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;

#[test]
fn subagents_resolve_environment_defaults_explicit_inheritance_and_model_allowlists() {
    let workspace = Workspace::new();
    let settings = json!({
        "env":{
            "CLAUDE_CODE_SUBAGENT_MODEL":"haiku",
            "CLAUDE_CODE_SUBAGENT_EFFORT":"high",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL":"claude-haiku-4-5"
        },
        "availableModels":["claude-opus-4-7","haiku","claude-sonnet-4-6","claude-sonnet-5-2"]
    });
    let definitions = json!({
        "worker":{"description":"Review.","prompt":"Review."},
        "inherit":{"description":"Inherit.","prompt":"Review.","model":"inherit"},
        "coordinator":{"description":"Coordinate.","prompt":"Coordinate.","model":"sonnet"},
        "nested":{"description":"Check.","prompt":"Review.","model":"sonnet"},
        "blocked":{"description":"Review.","prompt":"Review.","model":"blocked-model"}
    });
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            (
                "default",
                "Agent",
                json!({"description":"Review","prompt":"Review","subagent_type":"worker"}),
            ),
            (
                "inherit",
                "Agent",
                json!({"description":"Review","prompt":"Review","subagent_type":"inherit"}),
            ),
            (
                "coordinate",
                "Agent",
                json!({"description":"Coordinate","prompt":"Coordinate","subagent_type":"coordinator","model":"opus","effort":"medium"}),
            ),
            (
                "blocked",
                "Agent",
                json!({"description":"Review","prompt":"Review","subagent_type":"blocked"}),
            ),
            (
                "explore",
                "Agent",
                json!({"description":"Explore","prompt":"Explore","subagent_type":"Explore"}),
            ),
            (
                "plan",
                "Agent",
                json!({"description":"Plan","prompt":"Plan","subagent_type":"Plan"}),
            ),
        ]),
        reply("Default.", "end_turn"),
        reply("Inherited.", "end_turn"),
        tool_batch([(
            "nested",
            "Agent",
            json!({"description":"Review","prompt":"Review","subagent_type":"nested"}),
        )]),
        reply("Nested.", "end_turn"),
        reply("Coordinated.", "end_turn"),
        reply("Fallback.", "end_turn"),
        reply("Explored.", "end_turn"),
        reply("Planned.", "end_turn"),
        reply("Done.", "end_turn"),
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--model",
            "claude-opus-4-7",
            "--effort",
            "low",
            "--agents",
            &definitions.to_string(),
            "--settings",
            &settings.to_string(),
            "--tools=Agent,Read",
            "--",
            "Review the project",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(
        requests
            .iter()
            .map(|request| (
                request["model"].as_str().unwrap(),
                request["output_config"].get("effort").cloned(),
            ))
            .collect::<Vec<_>>(),
        [
            ("claude-opus-4-7", Some("low")),
            ("claude-haiku-4-5", None),
            ("claude-opus-4-7", Some("high")),
            ("claude-opus-4-7", Some("medium")),
            ("claude-sonnet-5-2", Some("medium")),
            ("claude-opus-4-7", Some("medium")),
            ("claude-haiku-4-5", None),
            ("claude-opus-4-7", Some("high")),
            ("claude-opus-4-7", Some("high")),
            ("claude-opus-4-7", Some("low")),
        ]
        .map(|(model, effort)| (model, effort.map(|value| json!(value))))
    );
}

#[test]
fn forced_subagent_models_ignore_model_overrides_and_honor_the_global_effort_cap() {
    let workspace = Workspace::new();
    let definitions = r#"{"worker":{"description":"Review.","prompt":"Review.","model":"inherit","effort":"low"}}"#;
    for (configured, expected) in [
        ("haiku", "claude-haiku-5-5"),
        ("inherit", "claude-opus-4-7"),
    ] {
        let settings = json!({
            "env":{
                "CLAUDE_CODE_SUBAGENT_MODEL_FORCE":"1",
                "CLAUDE_CODE_SUBAGENT_MODEL":configured,
                "CLAUDE_CODE_SUBAGENT_EFFORT":"low",
                "CLAUDE_CODE_EFFORT_LEVEL":"high"
            },
            "maxEffortLevel":"medium"
        });
        let server = FakeAnthropic::serving(vec![
            tool_batch([(
                "review",
                "Agent",
                json!({"description":"Review","prompt":"Review","subagent_type":"worker","model":"sonnet","effort":"low"}),
            )]),
            reply("Reviewed.", "end_turn"),
            reply("Done.", "end_turn"),
        ]);
        let output = noa_code_command(Some(&server), None)
            .env("XDG_CONFIG_HOME", &workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CODE_SUBAGENT_MODEL", "sonnet")
            .args([
                "-p",
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--model",
                "claude-opus-4-7",
                "--agents",
                definitions,
                "--settings",
                &settings.to_string(),
                "--tools=Agent",
                "--",
                "Review the project",
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        let requests = server.requests();
        assert_eq!(requests.len(), 3);
        let tool = requests[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "Agent")
            .unwrap();
        assert!(tool["input_schema"]["properties"].get("model").is_none());
        assert_eq!(requests[0]["model"], "claude-opus-4-7");
        assert_eq!(requests[1]["model"], expected);
        assert_eq!(requests[1]["output_config"]["effort"], "medium");
    }
}

#[test]
fn sending_a_message_resumes_a_subagent_at_its_turn_limit_with_the_original_history() {
    let workspace = Workspace::new();
    std::fs::write(workspace.path("input.txt"), "The original file contents.").unwrap();
    let definitions = json!({"reviewer":{
        "description":"Inspect a file.","prompt":"Review the requested file.",
        "model":"haiku","effort":"low","tools":["Read"],"maxTurns":1
    }});
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "launch",
            "Agent",
            json!({
                "description":"Review","prompt":"Read input.txt","subagent_type":"reviewer","name":"reviewer-one"
            }),
        )]),
        tool_batch([("read", "read", json!({"path":"input.txt"}))]),
        tool_batch([(
            "followup",
            "SendMessage",
            json!({
                "to":"reviewer-one","message":"Report what you found.","summary":"Summarize file"
            }),
        )]),
        reply("The requested review.", "end_turn"),
        reply("Reviewed.", "end_turn"),
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--model",
            "sonnet",
            "--agents",
            &definitions.to_string(),
            "--tools=Agent,SendMessage,Read",
            "--",
            "Review this project",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    for key in ["model", "output_config", "system", "tools"] {
        assert_eq!(requests[1][key], requests[3][key]);
    }
    let child = requests[3]["messages"].as_array().unwrap();
    assert_eq!(child.len(), 4);
    assert_eq!(child[0], requests[1]["messages"][0]);
    assert_eq!(child[1]["content"][0]["id"], "read");
    assert!(
        child[2]["content"][0]["content"]
            .as_str()
            .unwrap()
            .contains("The original file contents.")
    );
    assert_eq!(child[3]["content"][0]["text"], "Report what you found.");
    let first_report = requests[2]["messages"][2]["content"][0]["content"]
        .as_str()
        .unwrap();
    let id = first_report
        .lines()
        .find_map(|line| line.strip_prefix("Agent ID: "))
        .unwrap();
    assert!(first_report.contains("stopped after 1 turns"));
    let result = requests[4]["messages"][4]["content"][0]["content"]
        .as_str()
        .unwrap();
    assert!(result.contains(&format!("Agent ID: {id}")));
    assert!(result.ends_with("The requested review."));
    assert!(
        !requests[4]["messages"]
            .to_string()
            .contains("The original file contents.")
    );
}

#[test]
fn saved_subagent_history_can_be_reopened_only_with_its_parent_session_and_permissions() {
    let workspace = Workspace::new();
    let transcript = workspace.path("main.jsonl");
    let fork = workspace.path("fork.jsonl");
    std::fs::write(workspace.path("input.txt"), "Prior tool output.").unwrap();
    let definitions = json!({"reviewer":{
        "description":"Inspect a file.","prompt":"Original reviewer instructions.",
        "model":"haiku","effort":"low","tools":["Read"],"maxTurns":1,"autoCompactWindow":175000
    }});
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "launch",
            "Agent",
            json!({
                "description":"Review","prompt":"Read input.txt","subagent_type":"reviewer","name":"reviewer-one"
            }),
        )]),
        tool_batch([("read", "read", json!({"path":"input.txt"}))]),
        reply("Review started.", "end_turn"),
        tool_batch([(
            "resume",
            "SendMessage",
            json!({
                "to":"reviewer-one","message":"Finish the review."
            }),
        )]),
        reply_with_usage(
            "Resumed from the prior output.",
            "end_turn",
            json!({"input_tokens":150,"output_tokens":20}),
        ),
        reply("Review continued.", "end_turn"),
        tool_batch([(
            "denied",
            "SendMessage",
            json!({
                "to":"reviewer-one","message":"Review again."
            }),
        )]),
        reply("Permission change recorded.", "end_turn"),
        tool_batch([(
            "forked",
            "SendMessage",
            json!({
                "to":"reviewer-one","message":"Review another file."
            }),
        )]),
        reply("Fork has its own addresses.", "end_turn"),
    ]);
    let launch =
        |args: &[&str]| noa_code_in_state(Some(&server), args, "", None, Some(&workspace.0));
    let first = launch(&[
        "-p",
        "--cwd",
        workspace.0.to_str().unwrap(),
        "--session",
        transcript.to_str().unwrap(),
        "--model",
        "sonnet",
        "--agents",
        &definitions.to_string(),
        "--tools=Agent,SendMessage,Read",
        "--",
        "Start a review",
    ]);
    assert!(first.status.success(), "{}", text(&first).1);
    let store = workspace.path("noa-code/subagents");
    let directory = std::fs::read_dir(&store)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let child = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "jsonl")
        })
        .unwrap();
    for path in [&store, &directory, &child] {
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    let original = std::fs::read(&child).unwrap();
    let resumed = launch(&[
        "-p",
        "--resume",
        transcript.to_str().unwrap(),
        "--tools=Agent(reviewer),SendMessage,Read",
        "--",
        "Continue the review",
    ]);
    assert!(resumed.status.success(), "{}", text(&resumed).1);
    let appended = std::fs::read(&child).unwrap();
    assert!(appended.starts_with(&original) && appended.len() > original.len());
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    assert_eq!(saved.context.recorded_usage.len(), 6);
    let subagent_usage: Vec<_> = saved
        .context
        .recorded_usage
        .iter()
        .filter(|reply| reply.model.as_deref() == Some("claude-haiku-5-5"))
        .map(|reply| reply.tokens.input_tokens)
        .collect();
    assert_eq!(subagent_usage, [None, Some(150)]);
    let restricted = launch(&[
        "-p",
        "--resume",
        transcript.to_str().unwrap(),
        "--tools=Agent,SendMessage,Read",
        "--settings",
        r#"{"permissions":{"deny":["Read(./input.txt)"]}}"#,
        "--",
        "Review again",
    ]);
    assert!(restricted.status.success(), "{}", text(&restricted).1);
    let forked = launch(&[
        "-p",
        "--resume",
        transcript.to_str().unwrap(),
        "--session",
        fork.to_str().unwrap(),
        "--tools=Agent,SendMessage,Read",
        "--",
        "Review from the fork",
    ]);
    assert!(forked.status.success(), "{}", text(&forked).1);
    assert_eq!(std::fs::read(&child).unwrap(), appended);
    let requests = server.requests();
    assert_eq!(requests.len(), 10);
    let resumed_child = &requests[4];
    assert_eq!(
        requests[1]["context_management"]["edits"][0]["trigger"]["value"],
        142_000
    );
    assert_eq!(
        resumed_child["context_management"],
        requests[1]["context_management"]
    );
    assert_eq!(resumed_child["model"], "claude-haiku-5-5");
    assert_eq!(
        resumed_child["system"][0]["text"],
        "Original reviewer instructions."
    );
    assert_eq!(resumed_child["tools"], requests[1]["tools"]);
    assert!(
        resumed_child["messages"][2]["content"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Prior tool output.")
    );
    assert_eq!(
        resumed_child["messages"][3]["content"][0]["text"],
        "Finish the review."
    );
    let result = |request: &Value| {
        request["messages"].as_array().unwrap().last().unwrap()["content"][0].clone()
    };
    assert!(
        result(&requests[7])["content"]
            .as_str()
            .unwrap()
            .contains("permission settings have changed")
    );
    assert!(
        result(&requests[9])["content"]
            .as_str()
            .unwrap()
            .contains("No subagent with that ID or name")
    );
}
