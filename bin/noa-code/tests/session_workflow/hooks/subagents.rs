use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn sdk_subagent_start_adds_context_to_the_child_once_across_followups() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "launch",
            "Agent",
            json!({"description":"Review","prompt":"Review the input","subagent_type":"reviewer","name":"child"}),
        )]),
        reply("Initial child reply", "end_turn"),
        reply("Initial parent reply", "end_turn"),
        tool_batch([(
            "follow-up",
            "SendMessage",
            json!({"to":"child","message":"Check again"}),
        )]),
        reply("Follow-up child reply", "end_turn"),
        reply("Final parent reply", "end_turn"),
    ]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--tools=Agent,SendMessage",
            "--agents",
            r#"{"reviewer":{"description":"Review the input.","prompt":"Inspect the draft."}}"#,
        ],
    );
    stream.send(
        json!({"type":"control_request","request_id":"init","request":{
            "subtype":"initialize","hooks":{"SubagentStart":[
                {"matcher":"^reviewer$","hookCallbackIds":["child-start"]},
                {"matcher":"unrelated","hookCallbackIds":["unexpected"]}
            ]}
        }}),
    );
    assert_eq!(
        stream.until("control_response")["response"]["response"]["hooks_applied"],
        true
    );
    let mut metadata = Vec::new();
    for (uuid, prompt, result) in [
        (
            "550e8400-e29b-41d4-a716-446655440035",
            "Start review",
            "Initial parent reply",
        ),
        (
            "550e8400-e29b-41d4-a716-446655440036",
            "Continue review",
            "Final parent reply",
        ),
    ] {
        stream.send(stream_user(uuid, json!(prompt)));
        let callback = stream.until("control_request");
        let request = &callback["request"];
        let input = &request["input"];
        assert_eq!(request["callback_id"], "child-start");
        assert_eq!(input["agent_type"], "reviewer");
        assert_eq!(input["hook_event_name"], "SubagentStart");
        assert!(request.get("tool_use_id").is_none());
        metadata.push(input.clone());
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":callback["request_id"],"response":{
                "continue":false,"decision":"block","reason":"Cannot veto this event",
                "hookSpecificOutput":{"hookEventName":"SubagentStart","additionalContext":"Child-only context"}
            }
        }}));
        assert_eq!(stream.until("result")["result"], result);
    }
    assert_eq!(metadata[0], metadata[1]);
    assert!(metadata[0]["agent_id"].is_string());
    let requests = server.requests();
    assert_eq!(requests.len(), 6);
    for index in [1, 4] {
        assert_eq!(
            requests[index]["messages"]
                .to_string()
                .matches("Child-only context")
                .count(),
            1
        );
    }
    for index in [0, 2, 3, 5] {
        assert!(
            !requests[index]["messages"]
                .to_string()
                .contains("Child-only context")
        );
    }
    stream.finish();
}

#[test]
fn sdk_stop_failure_filters_by_api_error_and_ignores_decisions() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        "HTTP/1.1 401 Unauthorized\r\nContent-Length: 7\r\nConnection: close\r\n\r\ninvalid".into(),
        reply("Partial answer", "max_tokens"),
        reply("Recovered", "end_turn"),
    ]);
    let mut stream = PrintStream::start(&workspace, &server);
    stream.send(json!({"type":"control_request","request_id":"init","request":{
        "subtype":"initialize","hooks":{
            "Stop":[{"hookCallbackIds":["stop"]}],
            "StopFailure":[
                {"matcher":"rate_limit","hookCallbackIds":["unexpected"]},
                {"matcher":"authentication_failed|max_output_tokens","hookCallbackIds":["failure"]}
            ]
        }
    }}));
    assert_eq!(
        stream.until("control_response")["response"]["response"]["hooks_applied"],
        true
    );
    for (uuid, category, report_details) in [
        (
            "550e8400-e29b-41d4-a716-446655440037",
            "authentication_failed",
            "HTTP 401",
        ),
        (
            "550e8400-e29b-41d4-a716-446655440038",
            "max_output_tokens",
            "Maximum output tokens reached",
        ),
    ] {
        stream.send(stream_user(uuid, json!("Answer the fixture")));
        let callback = stream.until("control_request");
        let request = &callback["request"];
        assert_eq!(request["callback_id"], "failure");
        assert!(request.get("tool_use_id").is_none());
        assert_eq!(request["input"]["error"], category);
        assert!(
            request["input"]["error_details"]
                .as_str()
                .unwrap()
                .contains(report_details)
        );
        assert!(
            request["input"]["last_assistant_message"]
                .as_str()
                .unwrap()
                .starts_with("API Error: ")
        );
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":callback["request_id"],"response":{
                "decision":"block","reason":"Do not send this to the model","systemMessage":"Do not display",
                "continue":false,"stopReason":"Do not replace the API result"
            }
        }}));
        let result = stream.until("result");
        assert_eq!(result["is_error"], true);
        assert!(!result.to_string().contains("Do not replace"));
    }
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440039",
        json!("Try again"),
    ));
    let callback = stream.until("control_request");
    assert_eq!(callback["request"]["callback_id"], "stop");
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":callback["request_id"],"response":{}
    }}));
    assert_eq!(stream.until("result")["result"], "Recovered");
    assert_eq!(server.requests().len(), 3);
    assert!(
        !server.requests()[2]["messages"]
            .to_string()
            .contains("Do not send")
    );
    stream.finish();
}

#[test]
fn sdk_stop_hooks_continue_the_subagent_and_main_turn_in_separate_histories() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "launch",
            "Agent",
            json!({
                "description":"Review","prompt":"Inspect the draft",
                "subagent_type":"reviewer"
            }),
        )]),
        reply("Child draft", "end_turn"),
        reply("Child result", "end_turn"),
        reply("Main draft", "end_turn"),
        reply("Main result", "end_turn"),
    ]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--tools=Agent,SendMessage",
            "--agents",
            r#"{"reviewer":{"description":"Inspect a draft.","prompt":"Review the draft."}}"#,
        ],
    );
    stream.send(
        json!({"type":"control_request","request_id":"start","request":{
            "subtype":"initialize","hooks":{
                "SubagentStop":[{"matcher":"^reviewer$","hookCallbackIds":["child"]}],
                "Stop":[{"matcher":"UnusedMatcher","hookCallbackIds":["main"]}]
            }
        }}),
    );
    assert_eq!(
        stream.until("control_response")["response"]["response"]["hooks_applied"],
        true
    );
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440034",
        json!("Review the draft."),
    ));

    let mut sessions = Vec::new();
    for (event, callback, text, active, output) in [
        (
            "SubagentStop",
            "child",
            "Child draft",
            false,
            json!({
                "decision":"block","reason":"Check the claims again"
            }),
        ),
        ("SubagentStop", "child", "Child result", true, json!({})),
        (
            "Stop",
            "main",
            "Main draft",
            false,
            json!({
                "hookSpecificOutput":{"hookEventName":"Stop","additionalContext":"Summarize the checks"}
            }),
        ),
        ("Stop", "main", "Main result", true, json!({})),
    ] {
        let call = stream.until("control_request");
        let request = &call["request"];
        let input = &request["input"];
        assert_eq!(request["subtype"], "hook_callback");
        assert_eq!(request["callback_id"], callback);
        assert!(request.get("tool_use_id").is_none());
        assert_eq!(input["hook_event_name"], event);
        assert_eq!(input["stop_hook_active"], active);
        assert_eq!(input["last_assistant_message"], text);
        sessions.push((
            input["session_id"].clone(),
            input["transcript_path"].clone(),
        ));
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":call["request_id"],"response":output
        }}));
    }
    assert!(sessions.iter().all(|session| *session == sessions[0]));
    assert_eq!(stream.until("result")["result"], "Main result");
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    assert!(
        requests[2]["messages"]
            .to_string()
            .contains("Check the claims again")
    );
    assert!(
        !requests[3]["messages"]
            .to_string()
            .contains("Check the claims again")
    );
    assert!(
        requests[4]["messages"]
            .to_string()
            .contains("Summarize the checks")
    );
    stream.finish();
}

#[test]
fn sdk_tool_hooks_identify_the_saved_subagent_and_keep_feedback_in_its_history() {
    let workspace = Workspace::new();
    let path = workspace.path("input.txt");
    std::fs::write(&path, "Original contents").unwrap();
    let definitions = json!({"reviewer":{
        "description":"Inspect a file.","prompt":"Review without editing.",
        "tools":["Read"],"permissionMode":"plan"
    }})
    .to_string();
    let read = |id: &'static str| tool_batch([(id, "read", json!({"path":"input.txt"}))]);
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "launch",
            "Agent",
            json!({
                "description":"Review","prompt":"Inspect the input",
                "subagent_type":"reviewer","name":"reviewer-one"
            }),
        )]),
        read("child-first"),
        reply("Reviewed.", "end_turn"),
        reply("Done.", "end_turn"),
        tool_batch([(
            "resume",
            "SendMessage",
            json!({"to":"reviewer-one","message":"Review again."}),
        )]),
        read("child-second"),
        reply("Checked twice.", "end_turn"),
        reply("Done again.", "end_turn"),
    ]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &["--tools=Agent,SendMessage,Read", "--agents", &definitions],
    );
    stream.send(
        json!({"type":"control_request","request_id":"start","request":{
            "subtype":"initialize","hooks":{
                "PreToolUse":[{"matcher":"Read","hookCallbackIds":["observe"]}],
                "PostToolUse":[{"matcher":"Read","hookCallbackIds":["review"]}]
            }
        }}),
    );
    assert_eq!(
        stream.until("control_response")["response"]["response"]["hooks_applied"],
        true
    );

    let mut children = Vec::new();
    for (uuid, prompt, call_id) in [
        (
            "550e8400-e29b-41d4-a716-446655440032",
            "Start review",
            "child-first",
        ),
        (
            "550e8400-e29b-41d4-a716-446655440033",
            "Resume review",
            "child-second",
        ),
    ] {
        stream.send(stream_user(uuid, json!(prompt)));
        let pre = stream.until("control_request");
        let data = &pre["request"]["input"];
        assert_eq!(pre["request"]["callback_id"], "observe");
        assert_eq!(data["agent_type"], "reviewer");
        assert_eq!(data["permission_mode"], "plan");
        assert_eq!(data["tool_input"]["file_path"], json!(path));
        assert_eq!(data["tool_use_id"], call_id);
        let child = data["agent_id"].as_str().unwrap();
        let transcript = data["transcript_path"].as_str().unwrap();
        assert!(std::path::Path::new(transcript).is_file());
        assert!(transcript.ends_with(&format!("agent-{child}.jsonl")));
        children.push((child.to_owned(), transcript.to_owned()));
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":pre["request_id"],"response":{}
        }}));
        let post = stream.until("control_request");
        let data = &post["request"]["input"];
        assert_eq!(post["request"]["callback_id"], "review");
        assert_eq!(data["agent_id"], child);
        assert_eq!(data["transcript_path"], transcript);
        assert_eq!(
            data["tool_response"]["file"]["content"],
            "Original contents"
        );
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":post["request_id"],"response":{
                "hookSpecificOutput":{
                    "hookEventName":"PostToolUse",
                    "additionalContext":"Subagent-only guidance"
                }
            }
        }}));
        let result = stream.until("result");
        assert_eq!(result["subtype"], "success");
        assert_eq!(result["session_id"], data["session_id"]);
    }
    assert_eq!(children[0], children[1]);
    let requests = server.requests();
    assert_eq!(requests.len(), 8);
    for index in [2, 5, 6] {
        assert!(
            requests[index]["messages"]
                .to_string()
                .contains("Subagent-only guidance")
        );
    }
    for index in [0, 3, 4, 7] {
        assert!(
            !requests[index]["messages"]
                .to_string()
                .contains("Subagent-only guidance")
        );
    }
    stream.finish();
}
