use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::session_fixtures::saved_plan_session;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn generated_session_titles_are_searchable_and_yield_to_a_manual_name() {
    let workspace = Workspace::new();
    let id = "550e8400-e29b-41d4-a716-446655440048";
    let server = FakeAnthropic::serving_requests(
        5,
        |request| {
            if request["system"]
                .to_string()
                .contains("Write a short title")
            {
                assert!(request["tools"].as_array().is_none_or(Vec::is_empty));
                assert_eq!(request["model"], "test-small-model");
                assert_eq!(user_texts(request), ["Check the parser."]);
                reply("Parser review", "end_turn")
            } else {
                reply("Ready.", "end_turn")
            }
        },
        || {},
    );
    let launch = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("TERM", "xterm")
            .env_remove("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC")
            .env_remove("CLAUDE_CODE_DISABLE_TERMINAL_TITLE");
        command
    };
    let output = terminal_sequence(
        launch(),
        &[
            "--plain",
            "--no-compaction",
            "--session-id",
            id,
            "--settings",
            r#"{"env":{"ANTHROPIC_SMALL_FAST_MODEL":"test-small-model"}}"#,
        ],
        &[
            ("noa-code> ", "Check the parser.\n"),
            ("noa-code> ", "/exit\n"),
        ],
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let path = workspace.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert!(saved.name.is_none());
    assert_eq!(saved.display_name(), Some("Parser review"));
    let picker = terminal_sequence(
        launch(),
        &["--plain", "--resume"],
        &[("Choose a session number", "\n")],
    );
    let (stdout, stderr) = text(&picker);
    assert!(picker.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Parser review") || stderr.contains("Parser review"));

    let output = launch()
        .args([
            "-p",
            "--resume",
            "Parser review",
            "Continue the saved work.",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    assert_eq!(server.requests().len(), 3);
    let output = terminal_sequence(
        launch(),
        &["--plain", "--resume", "Parser review"],
        &[
            ("noa-code> ", "/rename Parser follow-up\n"),
            ("noa-code> ", "/clear\n"),
            (
                "noa-code> ",
                "Use the manual name in the new conversation.\n",
            ),
            ("noa-code> ", "/exit\n"),
        ],
    );
    assert!(output.status.success(), "{:?}", text(&output));
    assert_eq!(
        noa_code_agent::Session::read_name_or_title(&path)
            .unwrap()
            .as_deref(),
        Some("Parser follow-up")
    );
    let missing = launch()
        .args(["--resume", "Parser review"])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    let disabled_id = "550e8400-e29b-41d4-a716-446655440049";
    let mut disabled = launch();
    disabled.env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1");
    let output = terminal_sequence(
        disabled,
        &["--plain", "--no-compaction", "--session-id", disabled_id],
        &[
            ("noa-code> ", "Keep the title disabled.\n"),
            ("noa-code> ", "/exit\n"),
        ],
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let saved = noa_code_agent::Session::read(&workspace.path(&format!(
        "noa-code/sessions/{disabled_id}/interactive.jsonl"
    )))
    .unwrap();
    assert!(saved.display_name().is_none());
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    assert_eq!(
        requests
            .iter()
            .filter(|request| request["system"]
                .to_string()
                .contains("Write a short title"))
            .count(),
        1
    );
}

#[test]
fn background_session_titles_appear_in_agent_view_and_can_be_renamed() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "550e8400-e29b-41d4-a716-446655440065";
    let server = FakeAnthropic::serving_requests(
        2,
        |request| {
            if request["system"]
                .to_string()
                .contains("Write a short title")
            {
                assert_eq!(request["model"], "test-small-model");
                assert_eq!(user_texts(request), ["Review the fixture parser."]);
                reply("Parser background review", "end_turn")
            } else {
                reply("The background review is ready.", "end_turn")
            }
        },
        || {},
    );
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", state.path("config"))
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .env_remove("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC")
            .env_remove("CLAUDE_CODE_DISABLE_TERMINAL_TITLE");
        command
    };
    let run = |args: &[&str]| command().args(args).output().unwrap();
    let launch = run(&[
        "--bg",
        "--session-id",
        id,
        "--trust-project-instructions",
        "--settings",
        r#"{"env":{"ANTHROPIC_SMALL_FAST_MODEL":"test-small-model"}}"#,
        "Review the fixture parser.",
    ]);
    assert!(launch.status.success(), "{:?}", text(&launch));

    let rows = || {
        let output = run(&["agents", "--json"]);
        assert!(output.status.success(), "{:?}", text(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let rows = rows();
        if rows[0]["name"] == "Parser background review" && rows[0]["status"] == "idle" {
            assert_eq!(rows[0]["sessionId"], id);
            break;
        }
        assert!(Instant::now() < deadline, "{rows}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let path = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert!(saved.name.is_none());
    assert_eq!(saved.display_name(), Some("Parser background review"));
    let logs = run(&["logs", "Parser background review"]);
    assert!(logs.status.success(), "{:?}", text(&logs));
    assert!(text(&logs).0.contains("The background review is ready."));

    let attachment = terminal_sequence_with_stdout(
        command(),
        &["--resume", "Parser background review"],
        &[
            ("noa-code> ", "/rename Parser verified\r"),
            ("Session name: Parser verified", "\x1a"),
        ],
        true,
    );
    assert!(attachment.status.success(), "{:?}", text(&attachment));
    assert_eq!(rows()[0]["name"], "Parser verified");
    let stopped = run(&["stop", id]);
    assert!(stopped.status.success(), "{:?}", text(&stopped));
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn approving_a_plan_replaces_the_generated_session_title() {
    let workspace = Workspace::new();
    let draft = "# Parsing changes\nAdd tests for empty input.";
    let path = saved_plan_session(&workspace, draft);
    let mut journal = noa_code_agent::Session::open(&path).unwrap().into_journal();
    assert!(journal.set_generated_title("First draft").unwrap());
    drop(journal);
    let server = FakeAnthropic::serving_requests(
        3,
        move |request| {
            if request["system"]
                .to_string()
                .contains("Write a short title")
            {
                assert_eq!(user_texts(request), [draft]);
                return reply("Parse empty input", "end_turn");
            }
            if request["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "ExitPlanMode"))
            {
                return tool_batch([("review", "ExitPlanMode", json!({}))]);
            }
            reply("Plan approved.", "end_turn")
        },
        || {},
    );
    let child = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CODE_ENTRYPOINT", "sdk-py")
        .env("XDG_STATE_HOME", &workspace.0)
        .env_remove("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC")
        .env_remove("CLAUDE_CODE_DISABLE_TERMINAL_TITLE")
        .args([
            "-p",
            "--resume",
            path.to_str().unwrap(),
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-prompt-tool",
            "stdio",
            "--tools=Read,ExitPlanMode",
            "--settings",
            r#"{"plansDirectory":"plans"}"#,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stream = PrintStream::attach(child);
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440043",
        json!("Submit the current plan."),
    ));
    let approval = stream.until("control_request");
    assert_eq!(approval["request"]["tool_name"], "ExitPlanMode");
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":approval["request_id"],"response":{"behavior":"allow"}
    }}));
    assert_eq!(stream.until("result")["result"], "Plan approved.");
    stream.finish();
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(saved.display_name(), Some("Parse empty input"));
    assert_eq!(saved.context.approved_plan.as_deref(), Some(draft));
}
