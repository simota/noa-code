use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn sdk_emits_a_fresh_init_for_local_and_hook_blocked_turns() {
    let workspace = Workspace::new();
    let directory = workspace.path("library");
    std::fs::create_dir(&directory).unwrap();
    let plugin = workspace.path("local-plugin");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(plugin.join("skills/check")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"samples"}"#,
    )
    .unwrap();
    std::fs::write(plugin.join("skills/check/SKILL.md"), "Check examples.").unwrap();
    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &[
            "--no-session-persistence",
            "--tools=Read,Grep",
            "--betas=context-1m-2025-08-07",
            "--plugin-dir",
            plugin.to_str().unwrap(),
        ],
        &[("ANTHROPIC_BETAS", "fixture-beta-2000-01-01")],
    );
    let initialized = stream.control(
        "init",
        json!({"subtype":"initialize","hooks":{
            "UserPromptSubmit":[{"hookCallbackIds":["prompt"]}]
        }}),
    );
    assert_eq!(initialized["subtype"], "success");

    let context = json!({"type":"user","message":{"role":"user","content":"/context"}});
    stream.send(context.clone());
    let first = stream.event();
    assert_eq!(first["subtype"], "init");
    assert_eq!(first["model"], "claude-opus-5-5");
    assert_eq!(first["permissionMode"], "default");
    assert_eq!(first["tools"], json!(["Grep", "Read"]));
    assert_eq!(first["original_cwd"], json!(workspace.0));
    assert_eq!(first["betas"], json!(["context-1m-2025-08-07"]));
    assert_eq!(first["skills"], json!(["samples:check"]));
    assert_eq!(first["plugins"][0]["name"], "samples");
    assert_eq!(first["plugins"][0]["path"], json!(plugin));
    assert_eq!(first["additional_directories"], json!([]));
    assert!(
        first["slash_commands"]
            .as_array()
            .unwrap()
            .contains(&json!("context"))
    );
    assert_eq!(stream.until("result")["local_command"], "context");

    let changed_model = stream.control("model", json!({"subtype":"set_model","model":"sonnet"}));
    assert_eq!(changed_model["subtype"], "success");
    let changed_mode = stream.control(
        "mode",
        json!({"subtype":"set_permission_mode","mode":"plan"}),
    );
    assert_eq!(changed_mode["subtype"], "success");
    let registered = stream.control(
        "register",
        json!({"subtype":"register_repo_root","directory":directory,"reload_plugins":false}),
    );
    assert_eq!(registered["subtype"], "success");
    stream.send(context.clone());
    let second = stream.event();
    assert_eq!(second["subtype"], "init");
    assert_eq!(second["model"], "claude-sonnet-5-5");
    assert_eq!(second["permissionMode"], "plan");
    assert_eq!(second["additional_directories"], json!([directory]));
    assert_eq!(second["session_id"], first["session_id"]);
    assert_ne!(second["uuid"], first["uuid"]);
    assert_eq!(stream.until("result")["local_command"], "context");

    stream.send(json!({"type":"user","message":{"role":"user","content":"Stop this before the API request."}}));
    let callback = stream.event();
    assert_eq!(callback["type"], "control_request");
    assert_eq!(callback["request"]["callback_id"], "prompt");
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":callback["request_id"],
        "response":{"continue":false,"stopReason":"fixture block"}
    }}));
    let blocked = stream.event();
    assert_eq!(blocked["subtype"], "init");
    assert_eq!(blocked["model"], second["model"]);
    assert_eq!(blocked["permissionMode"], second["permissionMode"]);
    assert_eq!(blocked["session_id"], first["session_id"]);
    assert_eq!(stream.event()["subtype"], "informational");
    assert_eq!(
        stream.event()["result"],
        "Operation stopped by hook: fixture block"
    );

    stream.send(context);
    let last = stream.event();
    assert_eq!(last["subtype"], "init");
    assert_eq!(last["session_id"], first["session_id"]);
    assert_eq!(stream.until("result")["local_command"], "context");
    stream.finish();
}

#[test]
fn sdk_init_tracks_the_live_gateway_after_project_settings_change() {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    let settings_path = workspace.path(".claude/settings.json");
    std::fs::write(&settings_path, r#"{"env":{"ANTHROPIC_BASE_URL":"https://api.anthropic.com","ANTHROPIC_API_KEY":"sdk-synthetic-key"}}"#).unwrap();
    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &[
            "--no-session-persistence",
            "--setting-sources",
            "project",
            "--trust-project-instructions",
        ],
        &[("HTTPS_PROXY", "http://127.0.0.1:9")],
    );
    let initialized = stream.control(
        "init",
        json!({"subtype":"initialize","hooks":{
            "UserPromptSubmit":[{"hookCallbackIds":["guard"]}]
        }}),
    );
    assert_eq!(initialized["subtype"], "success");
    let blocked_turn = |stream: &mut PrintStream| {
        stream.send(json!({"type":"user","message":{"role":"user","content":"Block before a model request."}}));
        let callback = stream.until("control_request");
        assert_eq!(callback["request"]["callback_id"], "guard");
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":callback["request_id"],
            "response":{"continue":false,"stopReason":"fixture stop"}
        }}));
        let init = stream.event();
        assert_eq!(init["subtype"], "init");
        assert_eq!(stream.until("result")["num_turns"], 0);
        init
    };
    let first = blocked_turn(&mut stream);
    assert_eq!(first["apiKeySource"], "ANTHROPIC_API_KEY");
    assert_eq!(first["served_by_anthropic"], true);

    std::fs::write(&settings_path, r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:9","ANTHROPIC_API_KEY":"","ANTHROPIC_AUTH_TOKEN":"sdk-synthetic-token"},"apiKeyHelper":"touch helper-ran; printf sdk-synthetic-key"}"#).unwrap();
    let second = blocked_turn(&mut stream);
    assert_eq!(second["session_id"], first["session_id"]);
    assert_eq!(second["apiKeySource"], "apiKeyHelper");
    assert_eq!(second["served_by_anthropic"], false);
    assert!(
        second["tools"]
            .as_array()
            .unwrap()
            .contains(&json!("WebSearch"))
    );
    assert!(!workspace.path("helper-ran").exists());
    std::fs::write(&settings_path, r#"{"env":{"CLAUDE_CODE_USE_BEDROCK":"1","CLAUDE_CODE_SKIP_BEDROCK_AUTH":"1","ANTHROPIC_BEDROCK_BASE_URL":"https://bedrock-gateway.invalid","AWS_REGION":"us-east-1"}}"#).unwrap();
    let bedrock = blocked_turn(&mut stream);
    assert_eq!(bedrock["session_id"], first["session_id"]);
    let tools = bedrock["tools"].as_array().unwrap();
    assert!(!tools.contains(&json!("WebSearch")));
    assert!(tools.contains(&json!("WebFetch")));
    std::fs::write(
        &settings_path,
        r#"{"env":{"CLAUDE_CODE_USE_BEDROCK":"0","ANTHROPIC_API_KEY":"sdk-synthetic-key"}}"#,
    )
    .unwrap();
    let restored = blocked_turn(&mut stream);
    assert!(
        restored["tools"]
            .as_array()
            .unwrap()
            .contains(&json!("WebSearch"))
    );
    stream.finish();
}

#[test]
fn sdk_automatically_resumes_a_terminated_turn_before_the_next_host_prompt() {
    use noa_code_agent::{MessageLog, Session, SessionConfig, SessionResume, TaskInput};
    use noa_code_core::{Block, Message, Role};

    let workspace = Workspace::new();
    let path = workspace.path("terminated.jsonl");
    let mut journal = Session::create(
        &path,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
            permissions: "read-only".into(),
            compaction: false,
            system: String::new(),
            agent: None,
        },
    )
    .unwrap()
    .into_journal();
    journal.set_next_task(Some(TaskInput {
        text: "Original prompt.".into(),
        findings: None,
        handoff: None,
        checkpoint: None,
        message_uuid: None,
        turn_effort: Some("xhigh".into()),
        invoked_skills: Vec::new(),
    }));
    journal
        .append(
            &Message {
                role: Role::User,
                blocks: vec![Block::Text("Original prompt.".into())],
            },
            None,
        )
        .unwrap();
    journal
        .begin_tool_batch(&Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "terminated-call".into(),
                name: "bash".into(),
                input: json!({"command":"printf 'should not run'"}),
            }],
        })
        .unwrap();
    journal.dispatch_tools(&[0]).unwrap();
    drop(journal);
    SessionResume::open(&path)
        .unwrap()
        .record_termination(true)
        .unwrap();
    let prefix = std::fs::read(&path).unwrap();
    let server = FakeAnthropic::answering(&["Resumed.", "New reply."]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--resume",
            path.to_str().unwrap(),
            "--settings",
            r#"{"env":{"CLAUDE_CODE_RESUME_INTERRUPTED_TURN":"1","CLAUDE_CODE_RESUME_PROMPT":"/clear"}}"#,
        ],
    );
    stream.send(
        json!({"type":"control_request","request_id":"init","request":{"subtype":"initialize"}}),
    );
    assert_eq!(
        stream.until("control_response")["response"]["request_id"],
        "init"
    );
    assert_eq!(stream.until("result")["result"], "Resumed.");
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440063",
        json!("Next prompt."),
    ));
    assert_eq!(stream.until("result")["result"], "New reply.");
    stream.finish();
    let requests = server.requests();
    let [resumed, next] = requests.as_slice() else {
        panic!("expected two model requests, got {}", requests.len());
    };
    assert_eq!(resumed["output_config"]["effort"], "xhigh");
    assert_eq!(next["output_config"]["effort"], "medium");
    let resumed_text = resumed["messages"].to_string();
    assert_eq!(resumed_text.matches("Original prompt.").count(), 1);
    assert!(resumed_text.contains("/clear"));
    assert!(resumed_text.contains("Bash command killed by SIGTERM."));
    assert!(next["messages"].to_string().contains("Next prompt."));
    assert!(std::fs::read(&path).unwrap().starts_with(&prefix));
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.config.effort, "medium");
    let before_followup = &saved.task_inputs[saved.task_inputs.len() - 2];
    assert_eq!(
        before_followup.as_ref().unwrap().turn_effort.as_deref(),
        Some("xhigh"),
    );
    assert_eq!(
        saved
            .task_inputs
            .last()
            .unwrap()
            .as_ref()
            .unwrap()
            .turn_effort,
        None
    );
}
