use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[test]
fn sdk_apply_flag_hooks_replaces_only_live_hooks_and_clears_them_with_null() {
    let workspace = Workspace::new();
    let hooks = |name: &str| {
        json!({"UserPromptSubmit":[{"hooks":[{"type":"command",
            "command":format!("cat >> {name}.json; exit 2")
        }]}]})
    };
    let baseline = json!({"hooks":hooks("baseline")}).to_string();
    let mut stream = PrintStream::offline(
        &workspace,
        &["--no-session-persistence", "--settings", &baseline],
    );
    let patch = |stream: &mut PrintStream, id: &str, hooks| {
        stream.control(
            id,
            json!({"subtype":"apply_flag_settings","settings":{"hooks":hooks}}),
        )
    };
    let prompt = |stream: &mut PrintStream, content: &str| {
        stream.send(json!({"type":"user","message":{"role":"user","content":content}}));
        assert_eq!(stream.until("result")["num_turns"], 0);
    };
    let contents = |name| std::fs::read_to_string(workspace.path(name)).unwrap();

    let first = patch(&mut stream, "first", hooks("first"));
    assert_eq!(first["subtype"], "success", "{first}");
    prompt(&mut stream, "First hook");
    let one = contents("first.json");
    assert!(one.contains("First hook"));

    let second = patch(&mut stream, "second", hooks("second"));
    assert_eq!(second["subtype"], "success", "{second}");
    prompt(&mut stream, "Second hook");
    let two = contents("second.json");
    assert!(two.contains("Second hook"));
    assert_eq!(contents("first.json"), one);

    let duplicate = patch(&mut stream, "deduplicate", hooks("baseline"));
    assert_eq!(duplicate["subtype"], "success", "{duplicate}");
    prompt(&mut stream, "Duplicate hook");

    let cleared = patch(&mut stream, "clear", Value::Null);
    assert_eq!(cleared["subtype"], "success", "{cleared}");
    prompt(&mut stream, "Startup hook remains");
    assert_eq!(contents("first.json"), one);
    assert_eq!(contents("second.json"), two);
    let baseline = contents("baseline.json");
    assert!(baseline.contains("First hook"));
    assert!(baseline.contains("Second hook"));
    assert_eq!(baseline.matches("Duplicate hook").count(), 1);
    assert!(baseline.contains("Startup hook remains"));
    stream.finish();
}

#[test]
fn sdk_apply_flag_hooks_refreshes_file_watches_and_preserves_startup_watches() {
    let workspace = Workspace::new();
    let hooks = |name: &str| {
        json!({"FileChanged":[{"matcher":"watched.txt","hooks":[{"type":"command",
            "command":format!("cat > {name}.tmp && mv {name}.tmp {name}.json")
        }]}]})
    };
    let baseline = json!({"hooks":hooks("baseline")}).to_string();
    let mut stream = PrintStream::offline(
        &workspace,
        &["--no-session-persistence", "--settings", &baseline],
    );
    let initialized = stream.control("init", json!({"subtype":"initialize"}));
    assert_eq!(initialized["subtype"], "success");
    stream.send(json!({"type":"user","message":{"role":"user","content":"/stats"}}));
    assert_eq!(stream.until("result")["num_turns"], 0);

    let patch = |stream: &mut PrintStream, id: &str, hooks| {
        let response = stream.control(
            id,
            json!({"subtype":"apply_flag_settings","settings":{"hooks":hooks}}),
        );
        assert_eq!(response["subtype"], "success", "{response}");
    };
    let read = |name| {
        std::fs::read(workspace.path(name))
            .ok()
            .map(|bytes| serde_json::from_slice::<Value>(&bytes).unwrap())
    };
    let wait_for_event = |name, event| {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(input) = read(name).filter(|input| input["event"] == event) {
                return input;
            }
            assert!(Instant::now() < deadline, "Expected {event} in {name}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let watched = workspace.path("watched.txt");
    patch(&mut stream, "first", hooks("first"));
    std::fs::write(&watched, "added").unwrap();
    let first = wait_for_event("first.json", "add");
    assert_eq!(first["hook_event_name"], "FileChanged");
    assert_eq!(first["file_path"], watched.to_str().unwrap());
    assert_eq!(first["permission_mode"], "default");
    wait_for_event("baseline.json", "add");

    patch(&mut stream, "second", hooks("second"));
    std::fs::write(&watched, "modified").unwrap();
    let second = wait_for_event("second.json", "change");
    assert_eq!(second["session_id"], first["session_id"]);
    wait_for_event("baseline.json", "change");

    patch(&mut stream, "clear", Value::Null);
    std::fs::remove_file(&watched).unwrap();
    wait_for_event("baseline.json", "unlink");
    assert_eq!(read("first.json"), Some(first));
    assert_eq!(read("second.json"), Some(second));
    stream.finish();
}

#[test]
fn sdk_apply_flag_hooks_waits_for_the_next_turn_and_keeps_sdk_callbacks() {
    let workspace = Workspace::new();
    let mut stream = PrintStream::offline(&workspace, &["--no-session-persistence"]);
    let initialized = stream.control(
        "init",
        json!({"subtype":"initialize","hooks":{
            "UserPromptSubmit":[{"hookCallbackIds":["wait"]}]
        }}),
    );
    assert_eq!(initialized["subtype"], "success");
    let submit = |stream: &mut PrintStream, content| {
        stream.send(json!({"type":"user","message":{"role":"user","content":content}}));
        let callback = stream.until("control_request");
        assert_eq!(callback["request"]["callback_id"], "wait");
        assert_eq!(callback["request"]["input"]["prompt"], content);
        callback["request_id"].clone()
    };
    let complete = |stream: &mut PrintStream, id| {
        stream.send(
            json!({"type":"control_response","response":{"subtype":"success",
                "request_id":id,"response":{"continue":false,"stopReason":"fixture stop"}
            }}),
        );
        assert_eq!(stream.until("result")["num_turns"], 0);
    };
    let first = submit(&mut stream, "Current turn");
    let applied = stream.control(
        "apply",
        json!({"subtype":"apply_flag_settings","settings":{"hooks":{
            "UserPromptSubmit":[{"hooks":[{"type":"command","command":"cat > added.json"}]}]
        }}}),
    );
    assert_eq!(applied["subtype"], "success", "{applied}");
    complete(&mut stream, first);
    assert!(!workspace.path("added.json").exists());

    let second = submit(&mut stream, "Next turn");
    complete(&mut stream, second);
    let input = std::fs::read(workspace.path("added.json")).unwrap();
    let input: Value = serde_json::from_slice(&input).unwrap();
    assert_eq!(input["prompt"], "Next turn");
    stream.finish();
}

#[test]
fn sdk_effort_only_flag_update_is_visible_while_a_prompt_hook_is_running() {
    let workspace = Workspace::new();
    std::fs::write(workspace.path("pending.txt"), "fixture before next turn").unwrap();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--model",
            "claude-sonnet-5-5",
            "--effort",
            "medium",
        ],
    );
    let initialized = stream.control(
        "init",
        json!({"subtype":"initialize","hooks":{
            "UserPromptSubmit":[{"hookCallbackIds":["wait"]}]
        }}),
    );
    assert_eq!(initialized["subtype"], "success");
    stream.send(json!({"type":"user","message":{"role":"user","content":"Wait for the hook."}}));
    let callback = stream.until("control_request");
    assert_eq!(callback["request"]["subtype"], "hook_callback");
    let applied = stream.control(
        "apply",
        json!({"subtype":"apply_flag_settings","settings":{"effortLevel":"max"}}),
    );
    assert_eq!(applied["subtype"], "success", "{applied}");
    let current = stream.control("get", json!({"subtype":"get_settings"}));
    assert_eq!(
        current["response"]["applied"],
        json!({"model":"claude-sonnet-5-5","effort":"max"})
    );
    let permissions = stream.control("deny", json!({"subtype":"apply_flag_settings","settings":{"permissions":{"deny":["Read(./pending.txt)"]}}}));
    assert_eq!(permissions["subtype"], "success");
    let read = json!({"subtype":"read_file","path":"pending.txt"});
    let before = stream.control("before-next-turn", read.clone());
    assert_eq!(before["subtype"], "error");
    stream.send(json!({"type":"control_response","response":{"subtype":"success", "request_id":callback["request_id"],
        "response":{"continue":false,"stopReason":"fixture stop"}
    }}));
    assert_eq!(stream.until("result")["num_turns"], 0);
    let after = stream.control("after-turn", read);
    assert_eq!(after["subtype"], "error");
    stream.finish();
}
