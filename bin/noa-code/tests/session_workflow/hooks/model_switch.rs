use crate::support::cli::noa_code;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn streamed_model_controls_validate_and_persist_in_a_resumed_session_without_a_turn() {
    use noa_code_agent::{Session, SessionConfig};

    let workspace = Workspace::new();
    let path = workspace.path("model.jsonl");
    drop(
        Session::create(
            &path,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-haiku-5-5".into(),
                effort: "medium".into(),
                permissions: "workspace-write".into(),
                compaction: false,
                system: String::new(),
                agent: None,
            },
        )
        .unwrap(),
    );
    let original = std::fs::read(&path).unwrap();
    let frames = [
        json!({"subtype":"set_model","model":null}),
        json!({"subtype":"set_model","model":"sonnet"}),
        json!({"subtype":"set_model","model":42}),
        json!({"subtype":"set_model","model":"haiku"}),
        json!({"subtype":"set_model","model":"claude-opus-5-5"}),
        json!({"subtype":"get_context_usage","detail":"summary"}),
    ]
    .into_iter()
    .enumerate()
    .map(|(id, request)| {
        json!({"type":"control_request","request_id":id.to_string(),"request":request}).to_string()
            + "\n"
    })
    .collect::<String>();
    let output = noa_code(
        None,
        &[
            "-p",
            "--resume",
            path.to_str().unwrap(),
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--settings",
            r#"{"availableModels":["sonnet","opus"],"env":{"ANTHROPIC_DEFAULT_SONNET_MODEL":"claude-sonnet-5-5","ANTHROPIC_DEFAULT_OPUS_MODEL":"claude-opus-5-5","ANTHROPIC_AUTH_TOKEN":"fixture","ANTHROPIC_BASE_URL":"http://127.0.0.1:9"}}"#,
        ],
        &frames,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let responses = text(&output)
        .0
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(
        responses
            .iter()
            .all(|frame| frame["type"] == "control_response")
    );
    assert_eq!(responses.len(), 6);
    assert_eq!(
        responses[0]["response"]["response"],
        json!({"model":"claude-opus-5-5"})
    );
    assert_eq!(
        responses[1]["response"]["response"],
        json!({"model":"claude-sonnet-5-5"})
    );
    assert_eq!(responses[2]["response"]["error_code"], "invalid_request");
    assert_eq!(responses[3]["response"]["error_code"], "restricted_by_org");
    assert_eq!(responses[3]["response"]["model"], "claude-sonnet-5-5");
    assert_eq!(responses[4]["response"]["error_code"], "check_unreachable");
    assert_eq!(
        responses[4]["response"]["error"],
        "Network error. Please check your internet connection · model not changed"
    );
    assert_eq!(responses[4]["response"]["model"], "claude-sonnet-5-5");
    assert_eq!(
        responses[5]["response"]["response"]["model"],
        "claude-sonnet-5-5"
    );
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.config.model, "claude-sonnet-5-5");
    assert!(saved.messages.is_empty());
    assert!(std::fs::read(&path).unwrap().starts_with(&original));
}

#[test]
fn sdk_model_switch_hooks_preserve_denied_selections_and_deliver_the_latest_post_context() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::Block;

    let workspace = Workspace::new();
    let transcript = workspace.path("model-switch.jsonl");
    drop(
        Session::create(
            &transcript,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-opus-5-5".into(),
                effort: "medium".into(),
                permissions: "default".into(),
                compaction: false,
                system: String::new(),
                agent: None,
            },
        )
        .unwrap(),
    );
    let settings = json!({
        "env":{"ANTHROPIC_AUTH_TOKEN":"fixture","ANTHROPIC_BASE_URL":"invalid fixture endpoint"},
        "hooks":{
            "PreModelSwitch":[
                {"matcher":"claude-haiku-5-5","hooks":[{"type":"command","command":"cat > denied.json; echo fixture denied >&2; exit 2"}]},
                {"matcher":"claude-sonnet-5-5","hooks":[{"type":"command","command":"printf '%s\\n' '{\"systemMessage\":\"fixture switch notice\"}'"}]}
            ],
            "PostModelSwitch":[
                {"matcher":"claude-sonnet-5-5","hooks":[{"type":"command","command":"echo superseded guidance"}]},
                {"matcher":"claude-opus-5-5","hooks":[{"type":"command","command":"cat > final.json; printf '%s\\n' '{\"hookSpecificOutput\":{\"hookEventName\":\"PostModelSwitch\",\"additionalContext\":\"latest guidance\"}}'"}]}
            ]
        }
    });
    let mut frames = ["haiku", "sonnet", "opus"].into_iter().enumerate().map(|(id, model)| {
        format!("{}\n", json!({"type":"control_request","request_id":id.to_string(),"request":{"subtype":"set_model","model":model}}))
    }).collect::<String>();
    frames.push_str(&format!(
        "{}\n",
        stream_user(
            "e67dc7ad-f157-41b9-a0ef-b97f30000123",
            json!("Start the next request.")
        )
    ));
    let output = noa_code_in_state(
        None,
        &[
            "-p",
            "--resume",
            transcript.to_str().unwrap(),
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--settings",
            &settings.to_string(),
        ],
        &frames,
        None,
        Some(&workspace.0),
    );
    let (stdout, stderr) = text(&output);
    let replies: Vec<_> = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|frame| frame["type"] == "control_response")
        .map(|frame| frame["response"].clone())
        .collect();
    assert_eq!(replies.len(), 3, "{stdout}\n{stderr}");
    assert_eq!(replies[0]["error_code"], "blocked_by_hook");
    assert_eq!(
        replies[0]["error"],
        "Model switch blocked by a PreModelSwitch hook: fixture denied"
    );
    assert_eq!(replies[0]["model"], "claude-opus-5-5");
    assert_eq!(replies[1]["response"]["model"], "claude-sonnet-5-5");
    assert_eq!(replies[2]["response"]["model"], "claude-opus-5-5");
    let final_hook: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("final.json")).unwrap()).unwrap();
    assert_eq!(final_hook["source"], "sdk");
    assert_eq!(final_hook["from_model"], "claude-sonnet-5-5");
    let saved = Session::read(&transcript).unwrap();
    assert_eq!(saved.config.model, "claude-opus-5-5");
    assert!(stdout.contains("fixture switch notice"), "{stdout}");
    assert!(!saved.messages.iter().flat_map(|message| &message.blocks).any(|block| {
        matches!(block, Block::Text(text) | Block::ModelContext(text) if text.contains("fixture switch notice"))
    }));
    let context: Vec<_> = saved
        .messages
        .iter()
        .flat_map(|message| &message.blocks)
        .filter_map(|block| match block {
            Block::ModelContext(text) if text.contains("PostModelSwitch") => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        context,
        ["<system-reminder>\nPostModelSwitch hook context:\nlatest guidance\n</system-reminder>"],
        "{stdout}\n{stderr}"
    );
}

#[test]
fn sdk_model_switch_callbacks_preserve_control_order_and_feed_the_next_request() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::Block;

    let workspace = Workspace::new();
    let transcript = workspace.path("callback-model-switch.jsonl");
    drop(
        Session::create(
            &transcript,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-opus-5-5".into(),
                effort: "medium".into(),
                permissions: "default".into(),
                compaction: false,
                system: String::new(),
                agent: None,
            },
        )
        .unwrap(),
    );
    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &["--resume", transcript.to_str().unwrap()],
        &[("ANTHROPIC_BASE_URL", "invalid fixture endpoint")],
    );
    let reply = |stream: &mut PrintStream, call: &Value, output: Value| {
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":call["request_id"],"response":output
        }}));
    };
    let initialized = stream.control(
        "init",
        json!({"subtype":"initialize","hooks":{
            "PreModelSwitch":[{"matcher":"^claude-sonnet-5-5$","hookCallbackIds":["before"]}],
            "FutureHookEvent":[{"hookCallbackIds":["future"],"futureOption":true}],
            "PostModelSwitch":[{"matcher":"^claude-sonnet-5-5$","hookCallbackIds":["after"]}]
        }}),
    );
    assert_eq!(initialized["response"]["hooks_applied"], true);

    stream.send(
        json!({"type":"control_request","request_id":"denied","request":{
            "subtype":"set_model","model":"sonnet"
        }}),
    );
    let before = stream.until("control_request");
    let request = &before["request"];
    assert_eq!(request["subtype"], "hook_callback");
    assert_eq!(request["callback_id"], "before");
    assert_eq!(request["tool_use_id"].as_str().unwrap().len(), 36);
    assert_eq!(request["input"]["hook_event_name"], "PreModelSwitch");
    assert_eq!(request["input"]["from_model"], "claude-opus-5-5");
    assert_eq!(request["input"]["to_model"], "claude-sonnet-5-5");
    assert_eq!(request["input"]["requested_model"], "sonnet");
    assert_eq!(request["input"]["source"], "sdk");
    assert_eq!(request["input"]["transcript_path"], json!(transcript));
    assert!(request["input"].get("permission_mode").is_none());
    stream.send(
        json!({"type":"control_request","request_id":"queued","request":{
            "subtype":"get_settings"
        }}),
    );
    reply(
        &mut stream,
        &before,
        json!({"hookSpecificOutput":{
            "hookEventName":"PreModelSwitch","permissionDecision":"deny",
            "permissionDecisionReason":"callback denied"
        }}),
    );
    let denied = stream.until("control_response");
    assert_eq!(
        denied["response"],
        json!({
            "subtype":"error","request_id":"denied","error_code":"blocked_by_hook",
            "model":"claude-opus-5-5",
            "error":"Model switch blocked by a PreModelSwitch hook: callback denied"
        })
    );
    let queued = stream.until("control_response");
    assert_eq!(queued["response"]["request_id"], "queued");
    assert_eq!(
        queued["response"]["response"]["applied"]["model"],
        "claude-opus-5-5"
    );

    let patch = |stream: &mut PrintStream, id, model| {
        stream.send(json!({"type":"control_request","request_id":id,"request":{
            "subtype":"apply_flag_settings","settings":{"model":model}
        }}));
        let before = stream.until("control_request");
        assert_eq!(before["request"]["callback_id"], "before");
        assert_eq!(before["request"]["input"]["requested_model"], model);
        before
    };
    let before = patch(&mut stream, "patch-denied", "sonnet");
    reply(
        &mut stream,
        &before,
        json!({"decision":"block","reason":"patch denied"}),
    );
    assert_eq!(
        stream.until("control_response")["response"],
        json!({
            "subtype":"error","request_id":"patch-denied",
            "error":"Model switch blocked by a PreModelSwitch hook: patch denied"
        })
    );
    let before = patch(&mut stream, "unknown", "tenant/fixture");
    reply(&mut stream, &before, json!({}));
    let response = stream.event();
    assert_eq!(response["type"], "control_response", "{response}");
    assert_eq!(
        response["response"],
        json!({"subtype":"success","request_id":"unknown"})
    );
    let stale = stream.until("control_request");
    assert_eq!(stale["request"]["callback_id"], "after");
    assert_eq!(
        stale["request"]["input"]["hook_event_name"],
        "PostModelSwitch"
    );
    assert_eq!(
        stale["request"]["input"]["requested_model"],
        "tenant/fixture"
    );

    stream.send(stream_user(
        "e67dc7ad-f157-41b9-a0ef-b97f30000125",
        json!("/model sonnet"),
    ));
    let before = stream.until("control_request");
    let prompt_id = &before["request"]["input"]["prompt_id"];
    assert_eq!(before["request"]["callback_id"], "before");
    assert_eq!(before["request"]["input"]["source"], "command");
    assert_eq!(prompt_id.as_str().unwrap().len(), 36);
    reply(&mut stream, &before, json!({}));
    let (mut current, mut command_finished) = (None, false);
    while current.is_none() || !command_finished {
        let event = stream.event();
        match event["type"].as_str() {
            Some("control_request") => current = Some(event),
            Some("result") => {
                assert_eq!(event["is_error"], false);
                command_finished = true;
            }
            _ => {}
        }
    }
    let current = current.unwrap();
    assert_eq!(current["request"]["callback_id"], "after");
    assert_eq!(current["request"]["input"]["prompt_id"], *prompt_id);
    assert_eq!(current["request"]["input"]["from_model"], "tenant/fixture");
    assert_eq!(
        Session::read(&transcript).unwrap().config.model,
        "claude-sonnet-5-5"
    );
    stream.send(stream_user(
        "e67dc7ad-f157-41b9-a0ef-b97f30000124",
        json!("Read the next guidance."),
    ));
    for (call, guidance) in [(current, "current guidance"), (stale, "stale guidance")] {
        reply(
            &mut stream,
            &call,
            json!({"hookSpecificOutput":{
                "hookEventName":"PostModelSwitch","additionalContext":guidance
            }}),
        );
    }
    let result = stream.until("result");
    assert_eq!(result["is_error"], true);
    let saved = Session::read(&transcript).unwrap();
    assert_eq!(saved.config.model, "claude-sonnet-5-5");
    let context: Vec<_> = saved
        .messages
        .iter()
        .flat_map(|message| &message.blocks)
        .filter_map(|block| match block {
            Block::ModelContext(text) if text.contains("PostModelSwitch") => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        context,
        ["<system-reminder>\nPostModelSwitch hook context:\ncurrent guidance\n</system-reminder>"]
    );
    drop(stream.child.stdin.take());
    stream.child.wait().unwrap();
    stream.reader.join().unwrap();
}

#[test]
fn sdk_slash_model_enqueues_post_switch_callbacks_before_reporting_the_change() {
    let workspace = Workspace::new();
    let mut stream = PrintStream::offline(&workspace, &["--no-session-persistence"]);
    let initialized = stream.control(
        "init",
        json!({"subtype":"initialize","hooks":{
            "PreModelSwitch":[{"hookCallbackIds":["before"]}],
            "PostModelSwitch":[{"hookCallbackIds":["after-a","after-b"]}],
            "UserPromptSubmit":[{"hookCallbackIds":["prompt"]}]
        }}),
    );
    assert_eq!(initialized["response"]["hooks_applied"], true);

    let change_model = |stream: &mut PrintStream, command, from, to| {
        stream.send(json!({"type":"user","message":{"role":"user","content":command}}));
        let before = stream.event();
        assert_eq!(before["request"]["callback_id"], "before");
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":before["request_id"],"response":{}
        }}));

        let first = stream.event();
        let second = stream.event();
        let mut callbacks = [&first, &second];
        callbacks.sort_by(|left, right| {
            left["request"]["callback_id"]
                .as_str()
                .cmp(&right["request"]["callback_id"].as_str())
        });
        for (callback, name) in callbacks.into_iter().zip(["after-a", "after-b"]) {
            assert_eq!(callback["type"], "control_request", "{callback}");
            assert_eq!(callback["request"]["callback_id"], name);
            assert_eq!(callback["request"]["input"]["source"], "command");
            assert_eq!(callback["request"]["input"]["from_model"], from);
            assert_eq!(callback["request"]["input"]["to_model"], to);
        }
        let init = stream.event();
        assert_eq!(init["subtype"], "init");
        assert_eq!(init["model"], from);
        assert_eq!(stream.event()["type"], "assistant");
        let result = stream.event();
        assert_eq!(result["local_command"], "model");
        assert_eq!(result["num_turns"], 0);

        for callback in [first, second] {
            stream.send(json!({"type":"control_response","response":{
                "subtype":"success","request_id":callback["request_id"],"response":{}
            }}));
        }
    };

    change_model(
        &mut stream,
        "/model sonnet",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
    );
    stream.send(json!({"type":"user","message":{"role":"user","content":"Stop before the API."}}));
    let prompt = stream.event();
    assert_eq!(prompt["request"]["callback_id"], "prompt");
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":prompt["request_id"],
        "response":{"continue":false,"stopReason":"fixture stop"}
    }}));
    assert_eq!(stream.until("result")["num_turns"], 0);
    change_model(
        &mut stream,
        "/model opus",
        "claude-sonnet-5-5",
        "claude-opus-5-5",
    );
    stream.finish();
}
