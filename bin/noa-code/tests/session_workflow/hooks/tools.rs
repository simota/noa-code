use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn sdk_pretool_hook_rewrites_arguments_and_honors_denied_paths() {
    let workspace = Workspace::new();
    let write = |id: &'static str| {
        tool_batch([(
            id,
            "write",
            json!({"path":"original.txt","content":"original"}),
        )])
    };
    let server = FakeAnthropic::serving(vec![
        write("first"),
        reply("first complete", "end_turn"),
        write("second"),
        reply("second complete", "end_turn"),
    ]);
    let settings = json!({"permissions":{"deny":["Write(./blocked.txt)"]}}).to_string();
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &["--permission-mode", "default", "--settings", &settings],
    );
    stream.send(json!({"type":"control_request","request_id":"start","request":{
        "subtype":"initialize","hooks":{"PreToolUse":[{"matcher":"^Write$","hookCallbackIds":["rewrite"]}]}
    }}));
    let initialized = stream.until("control_response");
    assert_eq!(initialized["response"]["response"]["hooks_applied"], true);

    for (uuid, call_id, file) in [
        (
            "550e8400-e29b-41d4-a716-446655440030",
            "first",
            "approved.txt",
        ),
        (
            "550e8400-e29b-41d4-a716-446655440031",
            "second",
            "blocked.txt",
        ),
    ] {
        stream.send(stream_user(uuid, json!("write the fixture")));
        let callback = stream.until("control_request");
        let request = &callback["request"];
        assert_eq!(request["subtype"], "hook_callback");
        assert_eq!(request["callback_id"], "rewrite");
        assert_eq!(request["tool_use_id"], call_id);
        assert_eq!(request["input"]["tool_use_id"], call_id);
        assert_eq!(request["input"]["tool_name"], "Write");
        assert_eq!(request["input"]["permission_mode"], "default");
        assert_eq!(
            request["input"]["tool_input"],
            json!({"file_path":workspace.path("original.txt"),"content":"original"})
        );
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":callback["request_id"],"response":{
                "hookSpecificOutput":{
                    "hookEventName":"PreToolUse","permissionDecision":"allow",
                    "updatedInput":{"file_path":workspace.path(file),"content":"rewritten"},
                    "additionalContext":"fixture context"
                }
            }
        }}));
        assert_eq!(stream.until("result")["subtype"], "success");
    }
    assert_eq!(
        std::fs::read_to_string(workspace.path("approved.txt")).unwrap(),
        "rewritten"
    );
    assert!(!workspace.path("original.txt").exists());
    assert!(!workspace.path("blocked.txt").exists());
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    let first = requests[1]["messages"].as_array().unwrap();
    assert_eq!(
        first[first.len() - 2]["content"][0]["input"]["path"],
        "original.txt"
    );
    let success = &first.last().unwrap()["content"][0];
    assert_eq!(success["is_error"], false);
    assert!(
        success["content"]
            .as_str()
            .unwrap()
            .contains("fixture context")
    );
    let last = &requests[3]["messages"].as_array().unwrap().last().unwrap()["content"][0];
    assert_eq!(last["is_error"], true);
    assert!(
        last["content"]
            .as_str()
            .unwrap()
            .contains("denied by Claude Code settings")
    );
    stream.finish();
}

#[test]
fn sdk_posttool_hooks_distinguish_failures_from_rejections_and_replace_model_output() {
    let workspace = Workspace::new();
    let path = workspace.path("allowed.txt");
    std::fs::write(&path, "original body\n").unwrap();
    std::fs::write(workspace.path("blocked.txt"), "private fixture\n").unwrap();
    let server = FakeAnthropic::serving(
        ["allowed.txt", "missing.txt", "blocked.txt"]
            .into_iter()
            .flat_map(|name| {
                [
                    tool_batch([("read-one", "read", json!({"path":name}))]),
                    reply("done", "end_turn"),
                ]
            })
            .collect(),
    );
    let settings = json!({"permissions":{"deny":["Read(./blocked.txt)"]}}).to_string();
    let mut stream = PrintStream::start_with(&workspace, &server, &["--settings", &settings]);
    stream.send(
        json!({"type":"control_request","request_id":"init","request":{
            "subtype":"initialize","hooks":{
                "PostToolUse":[{"matcher":"Read","hookCallbackIds":["success"]}],
                "PostToolUseFailure":[{"matcher":"Read","hookCallbackIds":["failure"]}]
            }
        }}),
    );
    assert_eq!(
        stream.until("control_response")["response"]["response"]["hooks_applied"],
        true
    );
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440040",
        json!("read a fixture"),
    ));
    let callback = stream.until("control_request");
    let request = &callback["request"];
    assert_eq!(request["callback_id"], "success");
    assert_eq!(request["input"]["hook_event_name"], "PostToolUse");
    assert_eq!(request["input"]["tool_use_id"], "read-one");
    assert_eq!(
        request["input"]["tool_response"]["file"]["content"],
        "original body"
    );
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":callback["request_id"],"response":{
            "hookSpecificOutput":{
                "hookEventName":"PostToolUse",
                "additionalContext":"success context",
                "updatedToolOutput":{"type":"text","file":{"filePath":path,"content":"redacted",
                    "startLine":1,"numLines":1,"totalLines":1}}
            }
        }
    }}));
    assert_eq!(stream.until("result")["subtype"], "success");
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440041",
        json!("read another fixture"),
    ));
    let callback = stream.until("control_request");
    let request = &callback["request"];
    assert_eq!(request["callback_id"], "failure");
    assert_eq!(request["input"]["hook_event_name"], "PostToolUseFailure");
    assert_eq!(request["input"]["is_interrupt"], false);
    assert!(
        request["input"]["error"]
            .as_str()
            .unwrap()
            .contains("missing.txt")
    );
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":callback["request_id"],"response":{
            "hookSpecificOutput":{"hookEventName":"PostToolUseFailure","additionalContext":"retry context"}
        }
    }}));
    assert_eq!(stream.until("result")["subtype"], "success");

    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440042",
        json!("read the restricted fixture"),
    ));
    loop {
        let event = stream.event();
        assert_ne!(event["type"], "control_request", "{event}");
        if event["type"] == "result" {
            assert_eq!(event["subtype"], "success");
            break;
        }
    }
    let requests = server.requests();
    assert_eq!(requests.len(), 6);
    let [success, failed, denied] = [1, 3, 5].map(|index| {
        &requests[index]["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["content"][0]
    });
    assert_eq!(success["is_error"], false);
    let content = success["content"].as_str().unwrap();
    assert!(content.contains("redacted") && content.contains("success context"));
    assert!(!content.contains("original body"));
    assert_eq!(failed["is_error"], true);
    assert!(
        failed["content"]
            .as_str()
            .unwrap()
            .contains("retry context")
    );
    assert_eq!(denied["is_error"], true);
    assert!(
        denied["content"]
            .as_str()
            .unwrap()
            .contains("denied by Claude Code settings")
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "original body\n");
    stream.finish();
}
