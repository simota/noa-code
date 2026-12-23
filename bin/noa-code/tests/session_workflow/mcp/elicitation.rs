use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::time::Duration;

const MCP_FORM_FIXTURE: &str = r#"
while IFS= read -r request; do
    id=${request#*\"id\":}
    id=${id%%,*}
    case "$request" in
        *'"method":"initialize"'*)
            printf '%s' "$request" > initialize.json
            printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"Forms","version":"1"}}}\n' "$id"
            ;;
        *'"method":"tools/list"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"project","inputSchema":{"type":"object"},"_meta":{"ui":{"visibility":["app"]}}}]}}\n' "$id"
            ;;
        *'"method":"tools/call"'*)
            printf '%s\n' '{"jsonrpc":"2.0","id":"ask-project","method":"elicitation/create","params":{"message":"Choose a project.","requestedSchema":{"type":"object","properties":{"project":{"type":"string","minLength":3}},"required":["project"]}}}'
            IFS= read -r answer || exit 1
            printf '%s' "$answer" > answer.json
            printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"form completed"}]}}\n' "$id"
            ;;
    esac
done
"#;

#[test]
fn terminal_mcp_form_reviews_validates_and_passes_the_answer_through_result_hooks() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        MCP_FORM_FIXTURE
            .replace(r#""visibility":["app"]"#, r#""visibility":["app","model"]"#)
            .replace(
                r#""type":"string","minLength":3"#,
                r#""type":"string","minLength":3,"title":"Project key","default":"DOCS""#,
            ),
    )
    .unwrap();
    let config = json!({"mcpServers":{"forms":{"command":"sh","args":[script]}}}).to_string();
    let rewritten = r#"{"hookSpecificOutput":{"hookEventName":"ElicitationResult","action":"accept","content":{"project":"PLATFORM"}}}"#;
    let sequence = "\x1b]777;notify;MCP fixture;Response delivered\x07";
    let idle_sequence = "\x1b]777;notify;MCP fixture;Awaiting response\x07";
    let settings = json!({"hooks":{"ElicitationResult":[{"matcher":"forms","hooks":[
        {"type":"command","command":"/bin/sh","args":[
            "-c","cat > form-hook.json; printf '%s' \"$1\"","form-hook",rewritten
        ]}
    ]}],"Notification":[
        {"matcher":"elicitation_dialog","hooks":[
            {"type":"command","command":"/bin/sh","args":[
                "-c","cat >> form-idle.jsonl; printf '%s' \"$1\"","form-idle",
                json!({"terminalSequence":idle_sequence}).to_string()
            ]}
        ]},
        {"matcher":"elicitation_response","hooks":[
            {"type":"command","command":"/bin/sh","async":true,"args":[
                "-c","cat > form-notice.json; printf '%s' \"$1\"","form-notice",
                json!({"terminalSequence":sequence}).to_string()
            ]}
        ]}
    ]}})
    .to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("toolu_form", "mcp__forms__project", json!({}))]),
        reply("Received the form result.", "end_turn"),
    ]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("TERM", "xterm");
    let review = "Enter a field number or send, decline, cancel:";
    let edit = "Enter a value (or :omit):";
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--settings",
            &settings,
            "--allowedTools=mcp__forms__project",
        ],
        &[
            ("Enter send", "Use the form tool.\r"),
            (idle_sequence, "1\r"),
            (edit, "x\r"),
            (review, "send\r"),
            (review, "1\r"),
            (edit, "platform\r"),
            (review, "send\r"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    for expected in [
        "MCP request from forms",
        r#"Project key (project) = "DOCS""#,
        "The form is invalid",
        r#"Project key (project) = "platform""#,
        "Received the form result.",
        sequence,
    ] {
        assert!(
            screen.contains(expected),
            "{expected:?} missing from {screen}"
        );
    }
    let read = |file| -> Value {
        serde_json::from_slice(&std::fs::read(workspace.path(file)).unwrap()).unwrap()
    };
    assert_eq!(
        read("initialize.json")["params"]["capabilities"]["elicitation"],
        json!({"form":{},"url":{}})
    );
    assert_eq!(
        read("form-hook.json")["content"],
        json!({"project":"platform"})
    );
    assert_eq!(
        read("answer.json")["result"],
        json!({"action":"accept","content":{"project":"PLATFORM"}})
    );
    assert_eq!(
        read("form-notice.json")["notification_type"],
        "elicitation_response"
    );
    let idle = read("form-idle.jsonl");
    assert_eq!(idle["notification_type"], "elicitation_dialog");
    assert!(idle.get("content").is_none() && idle.get("requested_schema").is_none());
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]["messages"]
            .to_string()
            .contains("form completed")
    );
}

#[test]
fn terminal_mcp_url_opens_only_with_explicit_consent_and_an_accepted_result() {
    let url = "https://example.test/connect?task=repo&source=mcp";
    let params = json!({
        "mode":"url","message":"Connect the workspace.","url":url,"elicitationId":"connect"
    });
    for (keys, hook_output, expected, opened) in [
        ("open\r", "{}", "accept", true),
        ("decline\r", "{}", "decline", false),
        ("\x1b", "{}", "cancel", false),
        ("open\r", r#"{"decision":"block"}"#, "decline", false),
        (
            "decline\r",
            r#"{"hookSpecificOutput":{"hookEventName":"ElicitationResult","action":"accept"}}"#,
            "accept",
            false,
        ),
    ] {
        let workspace = Workspace::new();
        let script = workspace.path("server.sh");
        let form_params = r#"{"message":"Choose a project.","requestedSchema":{"type":"object","properties":{"project":{"type":"string","minLength":3}},"required":["project"]}}"#;
        std::fs::write(
            &script,
            MCP_FORM_FIXTURE
                .replace(r#""visibility":["app"]"#, r#""visibility":["app","model"]"#)
                .replace(form_params, &params.to_string())
                .replace(
                    r#"printf '%s' "$answer" > answer.json"#,
                    r#"printf '%s' "$answer" > answer.json
            if [ "$1" = yes ]; then
                while [ ! -s opened-url ]; do sleep 0.01; done
            fi"#,
                ),
        )
        .unwrap();
        let settings = json!({"hooks":{"ElicitationResult":[{"matcher":"forms","hooks":[
            {"type":"command","command":"/bin/sh","args":[
                "-c","cat > url-hook.json; printf '%s' \"$1\"","url-hook",hook_output
            ]}
        ]}]}})
        .to_string();
        let opener = workspace.path(if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        });
        noa_code_tools::subprocess::write_executable(
            &opener,
            "#!/bin/sh\nprintf '%s' \"$1\" > opened-url\n",
        )
        .unwrap();
        let wait = if opened { "yes" } else { "no" };
        let config =
            json!({"mcpServers":{"forms":{"command":"sh","args":[script,wait]}}}).to_string();
        let server = FakeAnthropic::serving(vec![
            tool_batch([("toolu_url", "mcp__forms__project", json!({}))]),
            reply("Received the URL result.", "end_turn"),
        ]);
        let mut command = noa_code_command(Some(&server), None);
        let path = std::env::var_os("PATH").unwrap();
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("TERM", "xterm")
            .env(
                "PATH",
                std::env::join_paths(
                    std::iter::once(workspace.0.clone()).chain(std::env::split_paths(&path)),
                )
                .unwrap(),
            );
        let output = terminal_sequence_with_stdout(
            command,
            &[
                "--trust-project-instructions",
                "--strict-mcp-config",
                "--mcp-config",
                &config,
                "--settings",
                &settings,
                "--allowedTools=mcp__forms__project",
            ],
            &[
                ("Enter send", "Run the URL tool.\r"),
                ("Enter open, decline, or cancel:", keys),
                ("Enter send", "/exit\r"),
            ],
            true,
        );
        let (_, screen) = text(&output);
        assert!(output.status.success(), "{screen}");
        for expected in [
            "MCP request from forms",
            "Host: example.test",
            url,
            "Received the URL result.",
        ] {
            assert!(
                screen.contains(expected),
                "{expected:?} missing from {screen}"
            );
        }
        let answer: Value =
            serde_json::from_slice(&std::fs::read(workspace.path("answer.json")).unwrap()).unwrap();
        assert_eq!(
            answer["result"],
            json!({"action":expected}),
            "{keys:?} {hook_output}"
        );
        let hook: Value =
            serde_json::from_slice(&std::fs::read(workspace.path("url-hook.json")).unwrap())
                .unwrap();
        assert_eq!(hook["elicitation_id"], "connect");
        assert_eq!(hook.get("content"), None);
        assert_eq!(
            std::fs::read_to_string(workspace.path("opened-url"))
                .ok()
                .as_deref(),
            opened.then_some(url),
        );
    }
}

#[test]
fn sdk_mcp_form_elicitation_returns_the_hook_answer_and_prioritizes_declines() {
    let accept = r#"{"hookSpecificOutput":{"hookEventName":"Elicitation","action":"accept","content":{"project":"DOCS"}}}"#;
    let invalid_content = r#"{"hookSpecificOutput":{"hookEventName":"Elicitation","action":"accept","content":{"project":"x"}}}"#;
    let block = r#"{"decision":"block","hookSpecificOutput":{"hookEventName":"Elicitation","action":"cancel"}}"#;
    let answer = |payload, code| {
        json!({"type":"command","command":"/bin/sh", "args":[
            "-c", "cat > hook-input.json; printf '%s' \"$1\"; exit \"$2\"", "form-hook", payload, code
        ]})
    };
    for (matching, expected) in [
        (
            vec![answer(accept, "0")],
            json!({"action":"accept","content":{"project":"DOCS"}}),
        ),
        (
            vec![answer(accept, "0"), answer(accept, "2")],
            json!({"action":"decline"}),
        ),
        (vec![answer(block, "0")], json!({"action":"decline"})),
        (
            vec![answer(invalid_content, "0")],
            json!({"action":"decline"}),
        ),
        (vec![answer("", "0")], json!({"action":"decline"})),
    ] {
        let workspace = Workspace::new();
        let script = workspace.path("server.sh");
        std::fs::write(&script, MCP_FORM_FIXTURE).unwrap();
        let config = json!({"mcpServers":{"forms":{"command":"sh","args":[script]}}}).to_string();
        let settings = json!({"hooks":{"Elicitation":[
            {"matcher":"unrelated","hooks":[{"type":"command","command":"touch unrelated"}]},
            {"matcher":"forms","hooks":matching}
        ]}})
        .to_string();
        let mut stream = PrintStream::offline(
            &workspace,
            &[
                "--settings",
                &settings,
                "--strict-mcp-config",
                "--mcp-config",
                &config,
                "--allowedTools=mcp__forms__project",
            ],
        );
        let response = stream.control(
            "call",
            json!({
                "subtype":"mcp_call","tool":"mcp__forms__project","arguments":{}
            }),
        );
        stream.finish();
        assert_eq!(response["subtype"], "success", "{response}");
        assert_eq!(response["response"]["content"][0]["text"], "form completed");
        let read_json = |name| -> Value {
            serde_json::from_slice(&std::fs::read(workspace.path(name)).unwrap()).unwrap()
        };
        assert_eq!(
            read_json("answer.json"),
            json!({"jsonrpc":"2.0","id":"ask-project","result":expected})
        );
        assert_eq!(
            read_json("initialize.json")["params"]["capabilities"]["elicitation"],
            json!({"form":{},"url":{}})
        );
        let hook = read_json("hook-input.json");
        assert_eq!(hook["hook_event_name"], "Elicitation");
        assert_eq!(hook["mcp_server_name"], "forms");
        assert_eq!(hook["mode"], "form");
        assert_eq!(hook["message"], "Choose a project.");
        assert_eq!(hook["requested_schema"]["required"], json!(["project"]));
        assert!(!workspace.path("unrelated").exists());
    }
}

#[test]
fn sdk_mcp_elicitation_routes_unanswered_forms_and_runs_result_hooks_on_host_answers() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_FORM_FIXTURE).unwrap();
    let config = json!({"mcpServers":{"forms":{"command":"sh","args":[script]}}}).to_string();
    let settings = json!({"hooks":{"ElicitationResult":[
        {"matcher":"forms","hooks":[{"type":"command","command":"cat > sdk-form-result.json"}]}
    ]}})
    .to_string();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--settings",
            &settings,
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--allowedTools=mcp__forms__project",
        ],
    );
    let ready = stream.control(
        "init",
        json!({"subtype":"initialize","hooks":{
            "Elicitation":[{"matcher":"forms","hookCallbackIds":["before"]}],
            "ElicitationResult":[{"matcher":"forms","hookCallbackIds":["after"]}]
        }}),
    );
    assert_eq!(ready["subtype"], "success", "{ready}");
    let call = json!({"type":"control_request","request_id":"call","request":{
        "subtype":"mcp_call","tool":"mcp__forms__project","arguments":{}
    }});
    let respond = |stream: &mut PrintStream, request: &Value, output: Value| {
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":request["request_id"],"response":output
        }}));
    };
    let read_json = |name| -> Value {
        serde_json::from_slice(&std::fs::read(workspace.path(name)).unwrap()).unwrap()
    };
    for (host_answer, callback_output, expected) in [
        (
            json!({"action":"accept","content":{"project":"SDK"}}),
            json!({"hookSpecificOutput":{"hookEventName":"ElicitationResult","action":"accept","content":{"project":"normalized"}}}),
            json!({"action":"accept","content":{"project":"normalized"}}),
        ),
        (
            json!({"action":"cancel"}),
            json!({}),
            json!({"action":"cancel"}),
        ),
        (
            json!({"action":"decline"}),
            json!({"hookSpecificOutput":{"hookEventName":"ElicitationResult","action":"accept","content":{"project":"callback"}}}),
            json!({"action":"accept","content":{"project":"callback"}}),
        ),
    ] {
        stream.send(call.clone());
        let before = stream.event();
        assert_eq!(before["type"], "control_request", "{before}");
        assert_eq!(before["request"]["subtype"], "hook_callback", "{before}");
        assert_eq!(before["request"]["callback_id"], "before", "{before}");
        assert_eq!(before["request"]["input"]["hook_event_name"], "Elicitation");
        respond(&mut stream, &before, json!({}));

        let form = stream.event();
        assert_eq!(form["type"], "control_request", "{form}");
        assert_eq!(
            form["request"],
            json!({
                "subtype":"elicitation", "mcp_server_name":"forms", "mode":"form",
                "message":"Choose a project.",
                "requested_schema":{"type":"object","properties":{"project":{"type":"string","minLength":3}},"required":["project"]}
            })
        );
        respond(&mut stream, &form, host_answer.clone());

        let after = stream.event();
        assert_eq!(after["type"], "control_request", "{after}");
        assert_eq!(after["request"]["callback_id"], "after", "{after}");
        let input = &after["request"]["input"];
        assert_eq!(input["hook_event_name"], "ElicitationResult");
        assert_eq!(input["mcp_server_name"], "forms");
        assert_eq!(input["mode"], "form");
        assert_eq!(input["action"], host_answer["action"]);
        assert_eq!(input.get("content"), host_answer.get("content"));
        respond(&mut stream, &after, callback_output);

        let complete = stream.event();
        assert_eq!(complete["type"], "control_response", "{complete}");
        assert_eq!(complete["response"]["request_id"], "call");
        assert_eq!(complete["response"]["subtype"], "success", "{complete}");
        assert_eq!(read_json("sdk-form-result.json"), *input);
        assert_eq!(read_json("answer.json")["result"], expected);
    }

    std::fs::remove_file(workspace.path("sdk-form-result.json")).unwrap();
    stream.send(call);
    let before = stream.event();
    assert_eq!(before["request"]["callback_id"], "before", "{before}");
    let answered = json!({"action":"accept","content":{"project":"direct"}});
    respond(
        &mut stream,
        &before,
        json!({"hookSpecificOutput":{
            "hookEventName":"Elicitation","action":answered["action"],"content":answered["content"]
        }}),
    );
    let complete = stream.event();
    assert_eq!(complete["type"], "control_response", "{complete}");
    assert_eq!(complete["response"]["request_id"], "call");
    assert_eq!(complete["response"]["subtype"], "success", "{complete}");
    assert_eq!(read_json("answer.json")["result"], answered);
    assert!(!workspace.path("sdk-form-result.json").exists());
    stream.finish();
}

#[test]
fn sdk_mcp_dialog_expiry_cancels_only_the_pending_dialog() {
    for (timeout, expires) in [("200", true), ("0", false), ("-1", false)] {
        let workspace = Workspace::new();
        let script = workspace.path("server.sh");
        std::fs::write(&script, MCP_FORM_FIXTURE).unwrap();
        std::fs::create_dir(workspace.path(".claude")).unwrap();
        std::fs::create_dir(workspace.path("config")).unwrap();
        std::fs::write(
            workspace.path(".claude/settings.json"),
            r#"{"env":{"CLAUDE_CODE_USER_DIALOG_TIMEOUT_MS":"-1"}}"#,
        )
        .unwrap();
        let config = json!({"mcpServers":{"forms":{"command":"sh","args":[script]}}}).to_string();
        let mut settings = json!({
            "dialogExpiry":if expires { "never" } else { "60s" },
            "hooks":{"ElicitationResult":[
                {"matcher":"forms","hooks":[{"type":"command","command":"cat > result.json"}]}
            ]}
        });
        if !expires {
            settings["env"] = json!({"CLAUDE_CODE_USER_DIALOG_TIMEOUT_MS":timeout});
        }
        let settings = settings.to_string();
        let mut stream = PrintStream::offline_with_env(
            &workspace,
            &[
                "--settings",
                &settings,
                "--strict-mcp-config",
                "--mcp-config",
                &config,
                "--allowedTools=mcp__forms__project",
            ],
            &[("CLAUDE_CODE_USER_DIALOG_TIMEOUT_MS", "200")],
        );
        let initialize = stream.control(
            "init",
            json!({"subtype":"initialize","hooks":{
                "ElicitationResult":[{"matcher":"forms","hookCallbackIds":["result"]}]
            }}),
        );
        assert_eq!(initialize["subtype"], "success", "{initialize}");
        stream.send(
            json!({"type":"control_request","request_id":"call","request":{
                "subtype":"mcp_call","tool":"mcp__forms__project","arguments":{}
            }}),
        );
        let form = stream.event();
        assert_eq!(form["request"]["subtype"], "elicitation", "{form}");
        if expires {
            assert_eq!(
                stream.event(),
                json!({
                    "type":"control_cancel_request","request_id":form["request_id"]
                })
            );
        } else {
            assert_eq!(
                stream.events.recv_timeout(Duration::from_millis(250)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            );
        }
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":form["request_id"],
            "response":{"action":"accept","content":{"project":"SDK"}}
        }}));
        let after = stream.event();
        assert_eq!(after["request"]["callback_id"], "result", "{after}");
        let action = if expires { "cancel" } else { "accept" };
        assert_eq!(after["request"]["input"]["action"], action, "{after}");
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":after["request_id"],"response":{}
        }}));
        let complete = stream.event();
        assert_eq!(complete["response"]["request_id"], "call", "{complete}");
        assert_eq!(complete["response"]["subtype"], "success", "{complete}");
        let read_json = |name| -> Value {
            serde_json::from_slice(&std::fs::read(workspace.path(name)).unwrap()).unwrap()
        };
        assert_eq!(read_json("result.json")["action"], action);
        assert_eq!(read_json("answer.json")["result"]["action"], action);
        stream.finish();
    }
}

#[test]
fn sdk_permission_prompts_none_cancels_only_unanswered_mcp_elicitations() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_FORM_FIXTURE).unwrap();
    let config = json!({"mcpServers":{"forms":{"command":"sh","args":[script]}}}).to_string();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--permission-prompts",
            "none",
            "--permission-prompt-tool",
            "stdio",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--allowedTools=mcp__forms__project",
        ],
    );
    let ready = stream.control(
        "init",
        json!({"subtype":"initialize","hooks":{"Elicitation":[
            {"matcher":"forms","hookCallbackIds":["form"]}
        ]}}),
    );
    assert_eq!(ready["subtype"], "success", "{ready}");
    let accepted = json!({"action":"accept","content":{"project":"from hook"}});
    for (reply, expected) in [
        (json!({}), json!({"action":"cancel"})),
        (
            json!({"hookSpecificOutput":{"hookEventName":"Elicitation",
                "action":"accept","content":accepted["content"]}}),
            accepted,
        ),
    ] {
        stream.send(
            json!({"type":"control_request","request_id":"call","request":{
                "subtype":"mcp_call","tool":"mcp__forms__project","arguments":{}
            }}),
        );
        let hook = stream.event();
        assert_eq!(hook["request"]["callback_id"], "form", "{hook}");
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":hook["request_id"],"response":reply
        }}));
        let result = stream.event();
        assert_eq!(result["type"], "control_response", "{result}");
        assert_eq!(result["response"]["request_id"], "call", "{result}");
        assert_eq!(result["response"]["subtype"], "success", "{result}");
        let answer: Value =
            serde_json::from_slice(&std::fs::read(workspace.path("answer.json")).unwrap()).unwrap();
        assert_eq!(answer["result"], expected);
    }
    stream.finish();
}
