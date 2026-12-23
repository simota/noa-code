use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn terminal_permission_notifies_while_a_write_waits_for_approval() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir_all(config.join("themes")).unwrap();
    std::fs::write(
        config.join("themes/permission.json"),
        r##"{"overrides":{"permission":"#2468ac"}}"##,
    )
    .unwrap();
    let marker = "\x1b]777;notify;Permission fixture;Waiting for approval\x07";
    let settings = json!({
        "theme":"custom:permission",
        "permissions":{"ask":["Write(./note.txt)"]},
        "hooks":{"Notification":[{"matcher":"permission_prompt","hooks":[{
            "type":"command","command":"/bin/sh","args":[
                "-c","cat >> permission-notices.jsonl; printf '%s' \"$1\"",
                "permission-notice",json!({"terminalSequence":marker}).to_string()
            ]
        }]}]}
    })
    .to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "terminal-write",
            "write",
            json!({"path":"note.txt","content":"approved"}),
        )]),
        reply("The tool result was received.", "end_turn"),
    ]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("TERM", "xterm")
        .env_remove("NO_COLOR");
    let output = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions", "--settings", &settings],
        &[
            ("Enter send", "Write the fixture file.\r"),
            (marker, "yes\r"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    let prompt = screen.find("Approval required").unwrap();
    let notice = screen.find(marker).unwrap();
    assert!(prompt < notice, "{screen}");
    assert!(
        screen[prompt..notice].contains("\x1b[38;2;36;104;172m── Reply"),
        "{screen}"
    );
    let notices = std::fs::read(workspace.path("permission-notices.jsonl")).unwrap();
    let notice: Value = serde_json::from_slice(&notices).unwrap();
    assert_eq!(notice["hook_event_name"], "Notification");
    assert_eq!(notice["notification_type"], "permission_prompt");
    assert!(notice.get("tool_input").is_none());
    assert_eq!(
        std::fs::read_to_string(workspace.path("note.txt")).unwrap(),
        "approved"
    );
}

#[test]
fn plain_terminal_notifies_for_a_permission_request_without_notification_hooks() {
    let workspace = Workspace::new();
    let settings = json!({
        "permissions":{"ask":["Write(./note.txt)"]},
        "preferredNotifChannel":"ghostty"
    });
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "terminal-write",
            "write",
            json!({"path":"note.txt","content":"approved"}),
        )]),
        reply("The tool result was received.", "end_turn"),
    ]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("TERM", "xterm")
        .env_remove("TMUX");
    let marker = "\x1b]777;notify;noa-code;Claude needs your permission\x07";
    let output = terminal_sequence(
        command,
        &[
            "--plain",
            "--trust-project-instructions",
            "--settings",
            &settings.to_string(),
        ],
        &[
            ("noa-code> ", "Write the fixture file.\r"),
            (marker, "yes\x17no\x17\x19\x1by\r"),
            ("noa-code> ", "/exit\r"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let (_, screen) = text(&output);
    assert_eq!(screen.matches(marker).count(), 1);
    assert!(screen.find("Type yes to approve").unwrap() < screen.find(marker).unwrap());
    assert_eq!(
        std::fs::read_to_string(workspace.path("note.txt")).unwrap(),
        "approved"
    );
}

#[test]
fn sdk_permission_prompt_notifies_while_an_approval_is_pending() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "write-1",
            "write",
            json!({"path":"note.txt","content":"private input"}),
        )]),
        reply("File saved", "end_turn"),
    ]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--permission-prompts",
            "host",
            "--permission-prompt-tool",
            "stdio",
            "--settings",
            r#"{"env":{"CLAUDE_CODE_DISABLE_PERMISSION_PROMPT_NOTIFY_HOOKS":"0"}}"#,
        ],
    );
    assert_eq!(
        stream.control(
            "init",
            json!({"subtype":"initialize","hooks":{"Notification":[
                {"matcher":"permission_prompt","hookCallbackIds":["waiting"]},
                {"matcher":"idle_prompt","hookCallbackIds":["unrelated"]}
            ]}}),
        )["subtype"],
        "success"
    );
    let respond = |stream: &mut PrintStream, request: &Value, result: Value| {
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":request["request_id"],"response":result
        }}));
    };
    stream
        .send(json!({"type":"user","message":{"role":"user","content":"Write the example file."}}));
    let approval = stream.until("control_request");
    assert_eq!(approval["request"]["subtype"], "can_use_tool", "{approval}");
    assert_eq!(approval["request"]["tool_use_id"], "write-1");
    let notification = stream.until("control_request");
    assert_eq!(notification["request"]["subtype"], "hook_callback");
    assert_eq!(notification["request"]["callback_id"], "waiting");
    let input = &notification["request"]["input"];
    assert_eq!(input["hook_event_name"], "Notification");
    assert_eq!(input["notification_type"], "permission_prompt");
    assert_eq!(input["cwd"], json!(workspace.0));
    assert!(!input.to_string().contains("private input"));
    assert!(!workspace.path("note.txt").exists());
    respond(&mut stream, &approval, json!({"behavior":"allow"}));
    assert_eq!(stream.until("result")["result"], "File saved");
    assert_eq!(
        std::fs::read_to_string(workspace.path("note.txt")).unwrap(),
        "private input"
    );
    respond(&mut stream, &notification, json!({"continue":false}));
    stream.finish();
}

#[test]
fn sdk_permission_prompts_none_respects_permissions_and_hooks_without_asking_host() {
    let workspace = Workspace::new();
    let write = |path| json!({"path":path,"content":"fixture"});
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            ("unanswered", "write", write("unanswered.txt")),
            ("allowed", "write", write("allowed.txt")),
            ("blocked", "write", write("blocked.txt")),
            ("hooked", "write", write("hooked.txt")),
        ]),
        reply("First turn complete", "end_turn"),
        tool_batch([("accepted-edit", "write", write("accepted.txt"))]),
        reply("Second turn complete", "end_turn"),
    ]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--permission-prompts",
            "none",
            "--permission-prompt-tool",
            "stdio",
            "--settings",
            r#"{"permissions":{"allow":["Write(./allowed.txt)"],"deny":["Write(./blocked.txt)"]}}"#,
        ],
    );
    let ready = stream.control(
        "init",
        json!({"subtype":"initialize","hooks":{"PermissionRequest":[
            {"matcher":"Write","hookCallbackIds":["write-permission"]}
        ]}}),
    );
    assert_eq!(ready["subtype"], "success", "{ready}");
    stream.send(json!({"type":"user","message":{"role":"user","content":"Write the files."}}));
    let mut denied = Vec::new();
    let mut checked = Vec::new();
    let result = loop {
        let event = stream.event();
        match event["type"].as_str() {
            Some("control_request") => {
                let request = &event["request"];
                assert_eq!(request["subtype"], "hook_callback", "{event}");
                assert_eq!(request["callback_id"], "write-permission");
                let path = request["input"]["tool_input"]["file_path"]
                    .as_str()
                    .unwrap();
                checked.push(path.to_owned());
                let response = if path.ends_with("/hooked.txt") {
                    json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest",
                         "decision":{"behavior":"allow"}}})
                } else {
                    json!({})
                };
                stream.send(json!({"type":"control_response","response":{
                    "subtype":"success","request_id":event["request_id"],"response":response
                }}));
            }
            Some("system") if event["subtype"] == "init" => {
                assert_eq!(event["permissionMode"], "default");
                assert!(
                    !event["tools"]
                        .as_array()
                        .unwrap()
                        .contains(&json!("AskUserQuestion")),
                    "{event}"
                );
            }
            Some("system") if event["subtype"] == "permission_denied" => denied.push(event),
            Some("result") => break event,
            _ => (),
        }
    };
    assert_eq!(result["result"], "First turn complete");
    assert_eq!(denied.len(), 2, "{denied:?}");
    assert_eq!(denied[0]["tool_use_id"], "unanswered");
    assert_eq!(denied[1]["tool_use_id"], "blocked");
    assert_eq!(denied[1]["decision_reason_type"], "rule");
    assert!(
        denied[0]["message"]
            .as_str()
            .unwrap()
            .contains("Nobody can approve")
    );
    assert!(denied[0].get("tool_input").is_none());
    assert_eq!(
        result["permission_denials"],
        json!([
            {"tool_name":"Write","tool_use_id":"unanswered",
                "tool_input":{"file_path":workspace.path("unanswered.txt"),"content":"fixture"}},
            {"tool_name":"Write","tool_use_id":"blocked",
                "tool_input":{"file_path":workspace.path("blocked.txt"),"content":"fixture"}}
        ])
    );
    checked.sort_unstable();
    assert_eq!(
        checked,
        ["hooked.txt", "unanswered.txt"].map(|name| workspace.path(name).display().to_string())
    );
    for path in ["allowed.txt", "hooked.txt"] {
        assert_eq!(
            std::fs::read_to_string(workspace.path(path)).unwrap(),
            "fixture"
        );
    }
    for path in ["unanswered.txt", "blocked.txt"] {
        assert!(!workspace.path(path).exists());
    }
    assert_eq!(
        stream.control(
            "mode",
            json!({"subtype":"set_permission_mode","mode":"acceptEdits"})
        )["subtype"],
        "success"
    );
    stream.send(json!({"type":"user","message":{"role":"user","content":"Write another file."}}));
    let result = loop {
        let event = stream.event();
        assert_ne!(event["type"], "control_request", "{event}");
        if event["type"] == "result" {
            break event;
        }
    };
    assert_eq!(result["result"], "Second turn complete");
    assert_eq!(result["permission_denials"], json!([]));
    assert_eq!(
        std::fs::read_to_string(workspace.path("accepted.txt")).unwrap(),
        "fixture"
    );
    stream.finish();
}

#[test]
fn sdk_can_use_tool_approves_a_write_replacement_without_overriding_deny_rules() {
    let workspace = Workspace::new();
    std::fs::write(workspace.path("blocked.txt"), "unchanged").unwrap();
    let request = json!({"path":"original.txt","content":"original"});
    let server = FakeAnthropic::serving(vec![
        tool_batch([("write-1", "write", request.clone())]),
        reply("File saved", "end_turn"),
        tool_batch([("write-2", "write", request.clone())]),
        reply("File rejected", "end_turn"),
    ]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--permission-prompt-tool",
            "stdio",
            "--settings",
            r#"{"permissions":{"deny":["Write(./blocked.txt)"]}}"#,
        ],
    );
    stream.send(json!({"type":"control_request","request_id":"start","request":{
        "subtype":"initialize","hooks":{"PostToolUse":[{"matcher":"Write","hookCallbackIds":["written"]}]}
    }}));
    assert_eq!(
        stream.until("control_response")["response"]["subtype"],
        "success"
    );
    let respond = |stream: &mut PrintStream, call: &Value, response: Value| {
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":call["request_id"],"response":response
        }}));
    };
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440063",
        json!("Create a file"),
    ));
    let approval = stream.until("control_request");
    assert_eq!(approval["request"]["subtype"], "can_use_tool");
    assert_eq!(approval["request"]["tool_name"], "Write");
    assert_eq!(approval["request"]["tool_use_id"], "write-1");
    assert_eq!(
        approval["request"]["input"],
        json!({
            "file_path":workspace.path("original.txt"),"content":"original"
        })
    );
    assert!(!workspace.path("original.txt").exists());
    let replacement = json!({"file_path":workspace.path("approved.txt"),"content":"approved"});
    respond(
        &mut stream,
        &approval,
        json!({"behavior":"allow","updatedInput":replacement}),
    );
    let post = stream.until("control_request");
    assert_eq!(post["request"]["callback_id"], "written");
    assert_eq!(post["request"]["input"]["tool_input"], replacement);
    respond(&mut stream, &post, json!({}));
    assert_eq!(stream.until("result")["result"], "File saved");
    assert_eq!(
        std::fs::read_to_string(workspace.path("approved.txt")).unwrap(),
        "approved"
    );
    assert!(!workspace.path("original.txt").exists());
    assert_eq!(
        server.requests()[1]["messages"][1]["content"][0]["input"],
        request
    );

    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440064",
        json!("Create another file"),
    ));
    let approval = stream.until("control_request");
    assert_eq!(approval["request"]["tool_use_id"], "write-2");
    respond(
        &mut stream,
        &approval,
        json!({"behavior":"allow","updatedInput":{
            "file_path":workspace.path("blocked.txt"),"content":"changed"
        }}),
    );
    assert_eq!(stream.until("result")["result"], "File rejected");
    assert_eq!(
        std::fs::read_to_string(workspace.path("blocked.txt")).unwrap(),
        "unchanged"
    );
    assert!(!workspace.path("original.txt").exists());
    let requests = server.requests();
    let messages = requests[3]["messages"].as_array().unwrap();
    let denied = &messages.last().unwrap()["content"][0];
    assert_eq!(denied["tool_use_id"], "write-2");
    assert_eq!(denied["is_error"], true);
    assert_eq!(denied["content"], "denied by Claude Code settings");
    stream.finish();
}
