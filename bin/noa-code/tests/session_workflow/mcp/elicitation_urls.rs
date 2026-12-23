use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn sdk_mcp_url_elicitation_reports_consent_and_only_completes_known_accepted_requests() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, r#"
while IFS= read -r request; do
    id=${request#*\"id\":}
    id=${id%%,*}
    case "$request" in
        *'"method":"initialize"'*)
            printf '%s' "$request" > url-init.json
            printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"Links","version":"1"}}}\n' "$id"
            ;;
        *'"method":"tools/list"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"connect","inputSchema":{"type":"object"},"_meta":{"ui":{"visibility":["app"]}}}]}}\n' "$id"
            ;;
        *'"method":"tools/call"'*'"arguments":{"deliver":true}'*)
            for completed in unknown approved approved; do
                printf '{"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":"%s"}}\n' "$completed"
            done
            printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"delivered"}]}}\n' "$id"
            ;;
        *'"method":"tools/call"'*)
            case "$request" in
                *'"decline":true'*) elicitation=declined ;;
                *) elicitation=approved ;;
            esac
            printf '{"jsonrpc":"2.0","id":"url-prompt","method":"elicitation/create","params":{"mode":"url","message":"Connect a workspace.","url":"https://example.test/connect?task=repo","elicitationId":"%s"}}\n' "$elicitation"
            IFS= read -r answer || exit 1
            printf '%s' "$answer" > "answer-$elicitation.json"
            if [ "$elicitation" = declined ]; then
                printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":"declined"}}'
            fi
            printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"finished"}]}}\n' "$id"
            if [ "$elicitation" = declined ]; then
                while [ ! -f release-notifications ]; do sleep 0.01; done
                for completed in declined unknown approved approved; do
                    printf '{"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":"%s"}}\n' "$completed"
                done
            fi
            ;;
    esac
done
"#).unwrap();
    let config = json!({"mcpServers":{"links":{"command":"sh","args":[script]}}}).to_string();
    let settings = json!({"hooks":{
        "ElicitationResult":[
            {"matcher":"links","hooks":[{"type":"command","command":"cat > url-result-hook.json"}]}
        ],
        "Notification":[
            {"matcher":"elicitation_response|elicitation_complete","hooks":[
                {"type":"command","command":"/bin/sh","args":["-c",
                    "cat >> notification-hook.jsonl; printf '%s' '{\"continue\":false,\"decision\":\"block\"}'"
                ]}
            ]}
        ]
    }})
    .to_string();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--settings",
            &settings,
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--allowedTools=mcp__links__connect",
        ],
    );
    assert_eq!(
        stream.control(
            "init",
            json!({"subtype":"initialize","hooks":{"Notification":[
                {"matcher":"elicitation_response","hookCallbackIds":["response-notice"]},
                {"matcher":"elicitation_complete","hookCallbackIds":["complete-notice"]},
                {"matcher":"permission_prompt","hookCallbackIds":["wrong-notice"]}
            ]}})
        )["subtype"],
        "success"
    );
    let read_json = |name: &str| -> Value {
        serde_json::from_slice(&std::fs::read(workspace.path(name)).unwrap()).unwrap()
    };
    let notify_input = |event: &Value, id, kind| {
        assert_eq!(event["type"], "control_request", "{event}");
        assert_eq!(event["request"]["subtype"], "hook_callback", "{event}");
        assert_eq!(event["request"]["callback_id"], id, "{event}");
        let input = &event["request"]["input"];
        assert_eq!(input["hook_event_name"], "Notification", "{input}");
        assert_eq!(input["notification_type"], kind);
        assert_eq!(input["cwd"], workspace.0.to_str().unwrap());
        assert!(input["message"].as_str().unwrap().contains("links"));
        assert!(!input.to_string().contains("example.test"));
        assert!(input.get("content").is_none());
        input["session_id"].clone()
    };
    let acknowledge = |stream: &mut PrintStream, event: &Value| {
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":event["request_id"],
            "response":{"continue":false,"decision":"block","systemMessage":"discard this"}
        }}));
    };

    for (id, action, decline) in [("approved", "accept", false), ("declined", "decline", true)] {
        stream.send(json!({"type":"control_request","request_id":id,"request":{
            "subtype":"mcp_call","tool":"mcp__links__connect","arguments":{"decline":decline}
        }}));
        let request = stream.event();
        assert_eq!(request["type"], "control_request", "{request}");
        assert_eq!(
            request["request"],
            json!({
                "subtype":"elicitation", "mcp_server_name":"links", "mode":"url",
                "message":"Connect a workspace.", "url":"https://example.test/connect?task=repo", "elicitation_id":id
            })
        );
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success", "request_id":request["request_id"],
            "response":{"action":action,"content":{"extra":"discarded"}}
        }}));
        let first = stream.event();
        let second = stream.event();
        let (notice, complete) = if first["type"] == "control_request" {
            (first, second)
        } else {
            (second, first)
        };
        assert_eq!(
            notify_input(&notice, "response-notice", "elicitation_response"),
            read_json("url-result-hook.json")["session_id"]
        );
        acknowledge(&mut stream, &notice);
        assert_eq!(complete["type"], "control_response", "{complete}");
        assert_eq!(complete["response"]["request_id"], id);
        assert_eq!(complete["response"]["subtype"], "success", "{complete}");
        let result = read_json("url-result-hook.json");
        assert_eq!(result["action"], action);
        assert_eq!(result["mode"], "url");
        assert_eq!(result["elicitation_id"], id);
        assert!(result.get("content").is_none());
        assert!(result.get("url").is_none());
        assert_eq!(
            read_json(&format!("answer-{id}.json")),
            json!({
                "jsonrpc":"2.0","id":"url-prompt","result":{"action":action}
            })
        );
    }
    std::fs::write(workspace.path("release-notifications"), "").unwrap();
    let first = stream.event();
    let second = stream.event();
    let (notice, event) = if first["type"] == "control_request" {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(
        notify_input(&notice, "complete-notice", "elicitation_complete"),
        event["session_id"]
    );
    acknowledge(&mut stream, &notice);
    assert_eq!(event["type"], "system", "{event}");
    assert_eq!(event["subtype"], "elicitation_complete");
    assert_eq!(event["mcp_server_name"], "links");
    assert_eq!(event["elicitation_id"], "approved");
    assert!(!event["uuid"].as_str().unwrap().is_empty());
    assert_eq!(
        read_json("url-result-hook.json")["session_id"],
        event["session_id"]
    );
    stream.send(
        json!({"type":"control_request","request_id":"deliver","request":{
            "subtype":"mcp_call","tool":"mcp__links__connect","arguments":{"deliver":true}
        }}),
    );
    let complete = stream.event();
    assert_eq!(complete["type"], "control_response", "{complete}");
    assert_eq!(complete["response"]["request_id"], "deliver");
    assert_eq!(
        complete["response"]["response"]["content"][0]["text"],
        "delivered"
    );
    assert_eq!(
        read_json("url-init.json")["params"]["capabilities"]["elicitation"],
        json!({"form":{},"url":{}})
    );
    stream.finish();
    let configured = std::fs::read_to_string(workspace.path("notification-hook.jsonl")).unwrap();
    let mut kinds: Vec<String> = configured
        .lines()
        .map(|line| {
            let input: Value = serde_json::from_str(line).unwrap();
            assert_eq!(input["session_id"], event["session_id"]);
            assert!(input.get("content").is_none());
            input["notification_type"].as_str().unwrap().to_owned()
        })
        .collect();
    kinds.sort();
    assert_eq!(
        kinds,
        [
            "elicitation_complete",
            "elicitation_response",
            "elicitation_response"
        ]
    );
}

const MCP_REQUIRED_URL_FIXTURE: &str = r#"
calls=0
while IFS= read -r request; do
    id=${request#*\"id\":}
    id=${id%%,*}
    case "$request" in
        *'"method":"initialize"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}}}}\n' "$id"
            ;;
        *'"method":"tools/list"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"connect","inputSchema":{"type":"object"},"_meta":{"ui":{"visibility":["app","model"]}}}]}}\n' "$id"
            ;;
        *'"method":"tools/call"'*)
            calls=$((calls + 1))
            printf '%s' "$calls" > calls
            case "$request" in
                *'"malformed":true'*)
                    printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32042,"message":"Authorization required","data":{"elicitations":[{"mode":"url","message":"Connect.","url":"https://example.test/connect","elicitationId":"login"},{"mode":"url","message":"Invalid.","url":"file:///tmp/file","elicitationId":"invalid"}]}}}\n' "$id"
                    ;;
                *)
                    if [ "$calls" -eq 1 ] || [ -f always-require ]; then
                        printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32042,"message":"Authorization required","data":{"elicitations":[{"mode":"url","message":"Connect the workspace.","url":"https://example.test/connect","elicitationId":"login"}]}}}\n' "$id"
                        if [ -f send-completion ]; then
                            (
                                while [ ! -f release-completion ]; do sleep 0.01; done
                                printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":"login"}}'
                            ) &
                        fi
                    else
                        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"connected"}]}}\n' "$id"
                    fi
                    ;;
            esac
            ;;
        *) printf '%s\n' "$request" > unexpected-frame ;;
    esac
done
"#;

#[test]
fn sdk_mcp_required_url_uses_hooks_and_leaves_unhandled_urls_for_the_caller() {
    let enabled = r#"{"hookSpecificOutput":{"hookEventName":"Elicitation","action":"accept"}}"#;
    for (hook, malformed, repeats, count, expected) in [
        ("", false, false, "1", "https://example.test/connect"),
        (enabled, false, false, "2", "connected"),
        (enabled, false, true, "2", "https://example.test/connect"),
        (enabled, true, false, "1", "invalid URL elicitation data"),
        (r#"{"decision":"block"}"#, false, false, "1", "declined"),
    ] {
        let workspace = Workspace::new();
        let script = workspace.path("server.sh");
        std::fs::write(&script, MCP_REQUIRED_URL_FIXTURE).unwrap();
        if repeats {
            std::fs::write(workspace.path("always-require"), "").unwrap();
        }
        let config = json!({"mcpServers":{"links":{"command":"sh","args":[script]}}}).to_string();
        let settings = json!({"hooks":{"Elicitation":[{"matcher":"links","hooks":[
            {"type":"command","command":"/bin/sh","args":[
                "-c","cat > required-hook.json; printf '%s' \"$1\"","required-hook",hook
            ]}
        ]}]}})
        .to_string();
        let mut stream = PrintStream::offline(
            &workspace,
            &[
                "--settings",
                &settings,
                "--strict-mcp-config",
                "--mcp-config",
                &config,
                "--allowedTools=mcp__links__connect",
            ],
        );
        assert_eq!(
            stream.control("init", json!({"subtype":"initialize"}))["subtype"],
            "success"
        );
        stream.send(json!({"type":"control_request","request_id":"call","request":{
            "subtype":"mcp_call","tool":"mcp__links__connect","arguments":{"malformed":malformed}
        }}));
        let response = stream.event();
        assert_eq!(response["type"], "control_response", "{response}");
        assert_eq!(response["response"]["request_id"], "call", "{response}");
        let actual = response["response"]["response"]["content"][0]["text"]
            .as_str()
            .or_else(|| response["response"]["error"].as_str())
            .unwrap();
        assert!(actual.contains(expected), "{actual:?}");
        assert_eq!(
            std::fs::read_to_string(workspace.path("calls")).unwrap(),
            count
        );
        let hook_input = workspace.path("required-hook.json");
        if malformed {
            assert!(!hook_input.exists());
        } else {
            let input: Value = serde_json::from_slice(&std::fs::read(hook_input).unwrap()).unwrap();
            assert_eq!(input["elicitation_id"], "login");
            assert_eq!(input["url"], "https://example.test/connect");
        }
        stream.finish();
        let unexpected =
            std::fs::read_to_string(workspace.path("unexpected-frame")).unwrap_or_default();
        assert!(!unexpected.contains("\"id\":"), "{unexpected}");
    }
}

#[test]
fn sdk_mcp_model_tool_retries_a_required_url_on_completion_with_original_arguments() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        MCP_REQUIRED_URL_FIXTURE.replace(
            r#"printf '%s' "$calls" > calls"#,
            r#"printf '%s' "$calls" > calls; printf '%s\n' "$request" >> calls.jsonl"#,
        ),
    )
    .unwrap();
    std::fs::write(workspace.path("send-completion"), "").unwrap();
    let config = json!({"mcpServers":{"links":{"command":"sh","args":[script],"alwaysLoad":true}}})
        .to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "toolu_link",
            "mcp__links__connect",
            json!({"workspace":"demo"}),
        )]),
        reply("The workspace is connected.", "end_turn"),
    ]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--allowedTools=mcp__links__connect",
        ],
    );
    assert_eq!(
        stream.control("init", json!({"subtype":"initialize"}))["subtype"],
        "success"
    );
    stream
        .send(json!({"type":"user","message":{"role":"user","content":"Connect the workspace."}}));
    let question = stream.until("control_request");
    assert_eq!(question["request"]["subtype"], "elicitation", "{question}");
    assert_eq!(question["request"]["elicitation_id"], "login");
    assert_eq!(
        std::fs::read_to_string(workspace.path("calls")).unwrap(),
        "1"
    );
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":question["request_id"],"response":{"action":"accept"}
    }}));
    std::fs::write(workspace.path("release-completion"), "").unwrap();
    let done = loop {
        let event = stream.until("system");
        if event["subtype"] == "elicitation_complete" {
            break event;
        }
    };
    assert_eq!(done["elicitation_id"], "login");
    assert_eq!(
        stream.until("result")["result"],
        "The workspace is connected."
    );
    stream.finish();
    let requests: Vec<Value> = std::fs::read_to_string(workspace.path("calls.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(requests.len(), 2);
    assert_ne!(requests[0]["id"], requests[1]["id"]);
    for request in &requests {
        assert_eq!(request["params"]["_meta"]["progressToken"], request["id"]);
        assert_eq!(request["params"]["name"], "connect");
    }
    assert_eq!(
        requests[0]["params"]["arguments"],
        requests[1]["params"]["arguments"]
    );
    assert_eq!(
        requests[1]["params"]["arguments"],
        json!({"workspace":"demo"})
    );
}

#[test]
fn terminal_mcp_required_urls_notify_while_waiting_behind_the_first_confirmation() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        MCP_REQUIRED_URL_FIXTURE.replace(
            r#""elicitationId":"login"}]}}}"#,
            r#""elicitationId":"login"},{"mode":"url","message":"Connect the second workspace.","url":"https://example.test/second","elicitationId":"second"}]}}}"#,
        ),
    )
    .unwrap();
    let config = json!({"mcpServers":{"links":{"command":"sh","args":[script]}}}).to_string();
    let sequence = "\x1b]777;notify;MCP fixture;Both URL confirmations waiting\x07";
    let settings = json!({"hooks":{"Notification":[{"matcher":"elicitation_url_dialog","hooks":[{
        "type":"command","command":"/bin/sh","args":[
            "-c", "cat >> notices.jsonl; if [ \"$(wc -l < notices.jsonl)\" -ge 2 ]; then printf '%s' \"$1\"; fi",
            "required-url-notice",json!({"terminalSequence":sequence}).to_string()
        ]
    }]}]}}).to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("toolu_link", "mcp__links__connect", json!({}))]),
        reply("Received the tool result.", "end_turn"),
    ]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("TERM", "xterm");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--settings",
            &settings,
            "--allowedTools=mcp__links__connect",
        ],
        &[
            ("Enter send", "Connect the workspace.\r"),
            (sequence, "decline\r"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(
        !screen.contains("Connect the second workspace."),
        "{screen}"
    );
    let first_url = screen.find("URL: https://example.test/connect").unwrap();
    let notice = screen.find(sequence).unwrap();
    assert!(first_url < notice, "{screen}");
    assert_eq!(
        std::fs::read_to_string(workspace.path("calls")).unwrap(),
        "1"
    );
    let notices = std::fs::read_to_string(workspace.path("notices.jsonl")).unwrap();
    let notices: Vec<Value> = notices
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(notices.len(), 2);
    for notice in notices {
        assert_eq!(notice["notification_type"], "elicitation_url_dialog");
        assert!(notice.get("url").is_none());
    }
    assert!(
        server.requests()[1]["messages"]
            .to_string()
            .contains("URL authorization was declined")
    );
}

#[test]
fn terminal_mcp_required_url_can_be_retried_manually_or_cancelled() {
    for (action, count, expected) in [
        ("\r", "2", "connected"),
        ("\x1b", "1", "URL authorization was cancelled"),
    ] {
        let workspace = Workspace::new();
        let script = workspace.path("server.sh");
        std::fs::write(&script, MCP_REQUIRED_URL_FIXTURE).unwrap();
        let program = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let opener = workspace.path(program);
        noa_code_tools::subprocess::write_executable(
            &opener,
            "#!/bin/sh\nprintf '%s' \"$1\" > opened-url\n",
        )
        .unwrap();
        let config = json!({"mcpServers":{"links":{"command":"sh","args":[script]}}}).to_string();
        let server = FakeAnthropic::serving(vec![
            tool_batch([("toolu_link", "mcp__links__connect", json!({}))]),
            reply("Received the tool result.", "end_turn"),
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
                "--allowedTools=mcp__links__connect",
            ],
            &[
                ("Enter send", "Connect the workspace.\r"),
                ("Enter open, decline, or cancel:", "open\r"),
                ("Waiting for MCP URL authorization", action),
                ("Enter send", "/exit\r"),
            ],
            true,
        );
        let (_, screen) = text(&output);
        assert!(output.status.success(), "{screen}");
        assert!(screen.contains("Received the tool result."), "{screen}");
        assert_eq!(
            std::fs::read_to_string(workspace.path("calls")).unwrap(),
            count
        );
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert!(
            requests[1]["messages"].to_string().contains(expected),
            "{requests:?}"
        );
    }
}
