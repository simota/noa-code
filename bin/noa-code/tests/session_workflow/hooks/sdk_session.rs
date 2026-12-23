use crate::support::cli::noa_code_command;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::time::Duration;

#[test]
fn sdk_instruction_callbacks_observe_startup_and_lazy_loads_without_holding_the_turn() {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path("src")).unwrap();
    std::fs::write(workspace.path("CLAUDE.md"), "Startup guide.").unwrap();
    std::fs::write(workspace.path("src/CLAUDE.md"), "Nested guide.").unwrap();
    std::fs::write(workspace.path("src/a.txt"), "Fixture input.").unwrap();
    let mut child = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
        .env("XDG_STATE_HOME", &workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("claude-config"))
        .env_remove("CLAUDE_CODE_DISABLE_CLAUDE_MDS")
        .env_remove("CLAUDE_CODE_DISABLE_FILE_MENTIONS")
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--model",
            "claude-sonnet-4-6",
            "--trust-project-instructions",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (events, receive) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            events
                .send(serde_json::from_str::<Value>(&line.unwrap()).unwrap())
                .unwrap();
        }
    });
    let mut send = |frame: Value| writeln!(input, "{frame}").unwrap();
    let next = || receive.recv_timeout(Duration::from_secs(5)).unwrap();
    send(
        json!({"type":"control_request","request_id":"init","request":{
            "subtype":"initialize","hooks":{"InstructionsLoaded":[
                {"matcher":"session_start", "hookCallbackIds":["startup"], "onFailure":"block"},
                {"matcher":"nested_traversal", "hookCallbackIds":["lazy"]},
                {"matcher":"compact", "hookCallbackIds":["unmatched"]}
            ]}
        }}),
    );
    let initialize = next();
    assert_eq!(initialize["response"]["subtype"], "success", "{initialize}");
    let startup = next();
    assert_eq!(startup["request"]["callback_id"], "startup", "{startup}");
    assert_eq!(
        startup["request"]["input"]["file_path"],
        workspace.path("CLAUDE.md").to_str().unwrap()
    );
    assert_eq!(startup["request"]["input"]["load_reason"], "session_start");
    assert!(startup["request"].get("tool_use_id").is_none());

    send(json!({"type":"user","message":{"role":"user","content":"Inspect @src/a.txt"}}));
    let mut lazy = None;
    let result = loop {
        let event = next();
        assert!(!event.to_string().contains("ignore this fixture output"));
        match event["type"].as_str() {
            Some("control_request") => {
                assert_eq!(event["request"]["callback_id"], "lazy", "{event}");
                assert!(lazy.replace(event).is_none());
            }
            Some("result") => break event,
            _ => {}
        }
    };
    assert!(
        result.to_string().contains("cannot build request"),
        "{result}"
    );
    let lazy = lazy.expect("the lazy callback was queued before the result");
    let data = &lazy["request"]["input"];
    assert_eq!(
        data["file_path"],
        workspace.path("src/CLAUDE.md").to_str().unwrap()
    );
    assert_eq!(
        data["trigger_file_path"],
        workspace.path("src/a.txt").to_str().unwrap()
    );
    assert_eq!(data["load_reason"], "nested_traversal");
    assert_eq!(
        data["session_id"],
        startup["request"]["input"]["session_id"]
    );

    for callback in [startup, lazy] {
        send(json!({"type":"control_response","response":{
            "request_id":callback["request_id"],"subtype":"success",
            "response":{"continue":false,"systemMessage":"ignore this fixture output"}
        }}));
    }
    send(json!({"type":"user","message":{"role":"user","content":"/context all"}}));
    let result = loop {
        let event = next();
        assert!(
            !event.to_string().contains("ignore this fixture output"),
            "{event}"
        );
        assert_ne!(event["type"], "control_request", "{event}");
        if event["type"] == "result" {
            break event;
        }
    };
    assert_eq!(result["local_command"], "context");
    send(json!({"type":"control_request","request_id":"end","request":{"subtype":"end_session"}}));
    assert_eq!(next()["response"]["request_id"], "end");
    drop(input);
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
}

#[test]
fn sdk_watch_paths_deliver_an_external_file_creation_without_a_model_request() {
    let workspace = Workspace::new();
    let watched = workspace.path("watched.txt");
    let mut child = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let (events, receive) = std::sync::mpsc::channel();
    let stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            events
                .send(serde_json::from_str::<Value>(&line.unwrap()).unwrap())
                .unwrap();
        }
    });
    let mut send = |frame: Value| writeln!(input, "{frame}").unwrap();
    let next = || receive.recv_timeout(Duration::from_secs(5)).unwrap();
    send(
        json!({"type":"control_request","request_id":"init","request":{
            "subtype":"initialize","hooks":{
                "SessionStart":[{"matcher":"startup","hookCallbackIds":["start"]}],
                "FileChanged":[{"hookCallbackIds":["file"]}]
            }
        }}),
    );
    assert_eq!(next()["response"]["response"]["hooks_applied"], true);
    send(json!({"type":"user","message":{"role":"user","content":"/stats"}}));
    let startup = next();
    assert_eq!(startup["request"]["callback_id"], "start");
    send(json!({"type":"control_response","response":{
        "request_id":startup["request_id"],"subtype":"success",
        "response":{"hookSpecificOutput":{"hookEventName":"SessionStart","watchPaths":[watched]}}
    }}));
    assert_eq!(next()["subtype"], "init");
    assert_eq!(next()["type"], "assistant");
    assert_eq!(next()["type"], "result");

    std::fs::write(&watched, "written outside noa-code").unwrap();
    let change = next();
    assert_eq!(change["request"]["callback_id"], "file");
    let payload = &change["request"]["input"];
    assert_eq!(payload["hook_event_name"], "FileChanged");
    assert_eq!(payload["event"], "add");
    assert_eq!(payload["file_path"], watched.to_str().unwrap());
    assert_eq!(
        payload["session_id"],
        startup["request"]["input"]["session_id"]
    );
    assert!(change["request"].get("tool_use_id").is_none());
    send(json!({"type":"control_response","response":{
        "request_id":change["request_id"],"subtype":"success",
        "response":{"hookSpecificOutput":{"hookEventName":"FileChanged","watchPaths":[]}}
    }}));
    send(json!({"type":"control_request","request_id":"end","request":{"subtype":"end_session"}}));
    assert_eq!(next()["response"]["request_id"], "end");
    drop(input);
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
}

#[test]
fn sdk_session_end_receives_the_old_session_on_clear_and_runs_exit_cleanup() {
    let workspace = Workspace::new();
    let settings = json!({"hooks":{"SessionEnd":[
        {"matcher":"^clear$", "hooks":[{"type":"command","command":"cat > cleared.json"}]},
        {"matcher":"other", "hooks":[{"type":"command","command":"cat > ended.json"}]}
    ]}});
    let mut child = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("XDG_STATE_HOME", &workspace.0)
        .env_remove("CLAUDE_CODE_SESSIONEND_HOOKS_TIMEOUT_MS")
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--settings",
            &settings.to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            send.send(serde_json::from_str::<Value>(&line.unwrap()).unwrap())
                .unwrap();
        }
    });
    let mut send = |frame: Value| writeln!(input, "{frame}").unwrap();
    let next = || receive.recv_timeout(Duration::from_secs(5)).unwrap();
    send(
        json!({"type":"control_request","request_id":"init","request":{
            "subtype":"initialize","hooks":{
                "SessionEnd":[
                    {"matcher":"^clear$", "hookCallbackIds":["clear"]},
                    {"matcher":"other", "hookCallbackIds":["disconnected"]}
                ],
                "SessionStart":[
                    {"matcher":"startup", "hookCallbackIds":["startup"]},
                    {"matcher":"clear", "hookCallbackIds":["started"]}
                ]
            }
        }}),
    );
    assert_eq!(next()["response"]["subtype"], "success");

    send(json!({"type":"user","message":{"role":"user","content":"/clear"}}));
    let call = next();
    assert_eq!(call["type"], "control_request", "{call}");
    assert_eq!(call["request"]["callback_id"], "clear");
    let data = &call["request"]["input"];
    assert_eq!(data["hook_event_name"], "SessionEnd");
    assert_eq!(data["reason"], "clear");
    assert_eq!(data["cwd"], workspace.0.to_str().unwrap());
    assert!(call["request"]["tool_use_id"].is_string());
    assert!(data["prompt_id"].is_string());
    send(json!({"type":"control_response","response":{
        "request_id":call["request_id"],"subtype":"success",
        "response":{"continue":false,"systemMessage":"This output is discarded."}
    }}));
    let reset = next();
    assert_eq!(reset["type"], "conversation_reset");
    assert_eq!(reset["session_id"], data["session_id"]);
    assert_eq!(reset["new_conversation_id"], reset["uuid"]);
    assert!(reset["timestamp"].as_str().unwrap().ends_with('Z'));
    let tasks = next();
    assert_eq!(tasks["subtype"], "background_tasks_changed");
    assert_eq!(tasks["session_id"], reset["session_id"]);
    assert_eq!(tasks["tasks"], json!([]));
    let start = next();
    assert_eq!(start["type"], "control_request");
    assert_eq!(start["request"]["callback_id"], "started");
    let start_data = &start["request"]["input"];
    assert_eq!(start_data["source"], "clear");
    send(json!({"type":"control_response","response":{
        "request_id":start["request_id"],"subtype":"success","response":{}
    }}));
    let init = next();
    assert_eq!(init["subtype"], "init");
    assert_ne!(init["session_id"], reset["new_conversation_id"]);
    assert_eq!(init["session_id"], start_data["session_id"]);
    let result = next();
    assert_eq!(result["type"], "result");
    assert_eq!(result["local_command"], "clear");
    assert_eq!(result["session_id"], init["session_id"]);
    assert_ne!(result["session_id"], data["session_id"]);

    send(json!({"type":"control_request","request_id":"end","request":{"subtype":"end_session"}}));
    assert_eq!(
        next(),
        json!({
            "type":"control_response","response":{"subtype":"success","request_id":"end"}
        })
    );
    assert_eq!(
        receive.recv_timeout(Duration::from_secs(5)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    );
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
    let cleared: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("cleared.json")).unwrap()).unwrap();
    assert_eq!(cleared["session_id"], data["session_id"]);
    assert_eq!(cleared["transcript_path"], data["transcript_path"]);
    assert_eq!(cleared["reason"], "clear");
    let ended: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("ended.json")).unwrap()).unwrap();
    assert_eq!(ended["session_id"], result["session_id"]);
    assert_eq!(ended["reason"], "other");
}

#[test]
fn sdk_clear_aliases_replay_the_command_in_the_new_session() {
    let workspace = Workspace::new();
    let mut stream = PrintStream::offline(
        &workspace,
        &["--replay-user-messages", "--no-session-persistence"],
    );
    let opened = stream.control("init", json!({"subtype":"initialize"}));
    assert_eq!(opened["subtype"], "success");

    let uuid = "550e8400-e29b-41d4-a716-446655440031";
    stream.send(stream_user(uuid, json!("/reset Fixture title")));
    let queued = stream.event();
    let started = stream.event();
    let reset = stream.event();
    let tasks = stream.event();
    let init = stream.event();
    let replay = stream.event();
    let result = stream.event();
    let completed = stream.event();
    for (state, event, session) in [
        ("queued", queued, &reset["session_id"]),
        ("started", started, &reset["session_id"]),
        ("completed", completed, &init["session_id"]),
    ] {
        assert_eq!(event["type"], "command_lifecycle");
        assert_eq!(event["state"], state);
        assert_eq!(event["command_uuid"], uuid);
        assert_eq!(&event["session_id"], session);
    }
    assert_eq!(reset["type"], "conversation_reset");
    assert_eq!(reset["user_message_uuid"], uuid);
    assert_eq!(tasks["subtype"], "background_tasks_changed");
    assert_eq!(init["subtype"], "init");
    assert_eq!(replay["session_id"], init["session_id"]);
    assert_eq!(replay["uuid"], uuid);
    assert_eq!(replay["isReplay"], true);
    assert!(replay["timestamp"].as_str().unwrap().ends_with('Z'));
    assert_eq!(
        replay["message"]["content"],
        "<command-name>/clear</command-name>\n            <command-message>clear</command-message>\n            <command-args>Fixture title</command-args>"
    );
    assert_eq!(result["local_command"], "reset");
    assert_eq!(result["session_id"], init["session_id"]);

    stream.send(json!({"type":"user","message":{"role":"user","content":"/new"}}));
    let reset = stream.event();
    assert_eq!(reset["type"], "conversation_reset");
    assert_eq!(reset["session_id"], init["session_id"]);
    assert_eq!(stream.event()["subtype"], "background_tasks_changed");
    let init = stream.event();
    assert_eq!(init["subtype"], "init");
    let result = stream.event();
    assert_eq!(result["local_command"], "new");
    assert_eq!(result["session_id"], init["session_id"]);
    stream.finish();
}
