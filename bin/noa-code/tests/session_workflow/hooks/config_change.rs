use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[test]
fn sdk_config_change_gates_skill_edits_and_updates_the_idle_command_catalog() {
    let workspace = Workspace::new();
    let directory = workspace.path(".claude/skills/sample");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("SKILL.md");
    let write = |description: &str| {
        std::fs::write(
            &path,
            format!("---\nname: sample\ndescription: {description}\n---\nFixture instructions.\n"),
        )
        .unwrap();
    };
    write("Original");
    let mut stream = PrintStream::offline(
        &workspace,
        &["--no-session-persistence", "--setting-sources", "project"],
    );
    let init = stream.control(
        "init",
        json!({"subtype":"initialize","hooks":{
            "ConfigChange":[
                {"matcher":"project_settings","hookCallbackIds":["unexpected"]},
                {"matcher":"^skills$","hookCallbackIds":["skill-reload"]}
            ]
        }}),
    );
    let before = json!({"name":"sample","description":"Original (project)","argumentHint":""});
    assert!(
        init["response"]["commands"]
            .as_array()
            .unwrap()
            .contains(&before)
    );

    let decide = |stream: &mut PrintStream, block: bool| {
        let event = stream.event();
        assert_eq!(event["type"], "control_request", "{event}");
        let request = &event["request"];
        assert_eq!(request["callback_id"], "skill-reload");
        assert_eq!(request["input"]["source"], "skills");
        assert_eq!(request["input"]["hook_event_name"], "ConfigChange");
        assert_eq!(request["input"]["file_path"], json!(path));
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":event["request_id"],
            "response":if block { json!({"decision":"block"}) } else { json!({}) }
        }}));
    };
    write("Rejected");
    decide(&mut stream, true);
    let reload = stream.control("check", json!({"subtype":"reload_skills"}));
    assert_eq!(reload["response"]["skills"], json!([before]));

    write("Accepted");
    decide(&mut stream, false);
    let updated = stream.event();
    assert_eq!(updated["subtype"], "commands_changed");
    let accepted = json!({"name":"sample","description":"Accepted (project)","argumentHint":""});
    assert!(updated["commands"].as_array().unwrap().contains(&accepted));

    std::fs::remove_file(&path).unwrap();
    decide(&mut stream, true);
    let reload = stream.control("kept", json!({"subtype":"reload_skills"}));
    assert_eq!(reload["response"]["skills"], json!([accepted]));

    write("Added again");
    decide(&mut stream, false);
    assert_eq!(stream.event()["subtype"], "commands_changed");
    std::fs::remove_file(&path).unwrap();
    decide(&mut stream, false);
    let removed = stream.event();
    assert_eq!(removed["subtype"], "commands_changed");
    assert!(
        !removed["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "sample")
    );
    stream.finish();
}

#[test]
fn sdk_config_change_reloads_approved_settings_hooks_and_keeps_sdk_file_watches() {
    for (source, path) in [
        ("user", "config/settings.json"),
        ("project", ".claude/settings.json"),
        ("local", ".claude/settings.local.json"),
    ] {
        sdk_reloads_settings_hooks(source, path);
    }
}

fn sdk_reloads_settings_hooks(source: &str, path: &str) {
    let workspace = Workspace::new();
    let settings = workspace.path(path);
    std::fs::create_dir(settings.parent().unwrap()).unwrap();
    let write = |name: &str| {
        std::fs::write(
            &settings,
            json!({"hooks":{
                "UserPromptSubmit":[{"hooks":[{"type":"command","command":
                    format!("touch {name}-prompt; printf '{name} hook\\n' >&2; exit 2")
                }]}],
                "FileChanged":[{"matcher":"settings-watch.txt","hooks":[{"type":"command","command":
                    format!("touch {name}-watch")
                }]}]
            }})
            .to_string(),
        )
        .unwrap();
    };
    write("original");
    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &["--no-session-persistence", "--setting-sources", source],
        &[("ANTHROPIC_BASE_URL", "invalid fixture endpoint")],
    );
    assert_eq!(
        stream.control(
            "init",
            json!({"subtype":"initialize","hooks":{
                "ConfigChange":[{"matcher":format!("^{source}_settings$"),"hookCallbackIds":["config"]}],
                "SessionStart":[{"matcher":"startup","hookCallbackIds":["start"]}],
                "UserPromptSubmit":[{"hookCallbackIds":["submit"]}],
                "FileChanged":[{"matcher":"^sdk-watch\\.txt$","hookCallbackIds":["sdk-file"]}]
            }})
        )["subtype"],
        "success"
    );
    let callback = |stream: &mut PrintStream, name: &str, answer: Value| {
        let event = stream.until("control_request");
        assert_eq!(event["request"]["callback_id"], name, "{event}");
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":event["request_id"],"response":answer
        }}));
        event["request"]["input"].clone()
    };
    let submit = |stream: &mut PrintStream, prompt: &str| {
        stream.send(json!({"type":"user","message":{"role":"user","content":prompt}}));
        assert_eq!(callback(stream, "submit", json!({}))["prompt"], prompt);
        stream.until("result")
    };

    let sdk_watch = workspace.path("sdk-watch.txt");
    stream.send(json!({"type":"user","message":{"role":"user","content":"/context"}}));
    callback(
        &mut stream,
        "start",
        json!({"hookSpecificOutput":{
            "hookEventName":"SessionStart","watchPaths":[sdk_watch]
        }}),
    );
    assert_eq!(stream.until("result")["is_error"], false);
    assert_eq!(submit(&mut stream, "Original")["num_turns"], 0);
    assert!(workspace.path("original-prompt").is_file());
    std::fs::remove_file(workspace.path("original-prompt")).unwrap();
    write("rejected");
    let change = callback(&mut stream, "config", json!({"decision":"block"}));
    assert_eq!(change["file_path"], json!(settings));
    assert_eq!(submit(&mut stream, "After rejection")["num_turns"], 0);
    assert!(workspace.path("original-prompt").is_file());
    assert!(!workspace.path("rejected-prompt").exists());
    std::fs::remove_file(workspace.path("original-prompt")).unwrap();

    write("accepted");
    assert_eq!(
        callback(&mut stream, "config", json!({}))["source"],
        format!("{source}_settings")
    );
    let deadline = Instant::now() + Duration::from_secs(4);
    while !workspace.path("accepted-watch").is_file() {
        assert!(
            Instant::now() < deadline,
            "the accepted FileChanged hook was not registered"
        );
        std::fs::write(workspace.path("settings-watch.txt"), "fixture").unwrap();
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(!workspace.path("rejected-watch").exists());
    assert_eq!(submit(&mut stream, "After approval")["num_turns"], 0);
    assert!(workspace.path("accepted-prompt").is_file());
    assert!(!workspace.path("original-prompt").exists());

    std::fs::write(&sdk_watch, "fixture").unwrap();
    let file = callback(&mut stream, "sdk-file", json!({}));
    assert_eq!(file["file_path"], json!(sdk_watch));
    assert_eq!(file["session_id"], change["session_id"]);

    std::fs::remove_file(&settings).unwrap();
    callback(&mut stream, "config", json!({}));
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if submit(&mut stream, "After removal")["num_turns"] == 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the deleted UserPromptSubmit hook stayed active"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
    stream.send(json!({"type":"user","message":{"role":"user","content":"/context"}}));
    assert_eq!(stream.until("result")["is_error"], false);
    stream.finish();
}

#[test]
fn sdk_config_change_updates_the_tool_catalog_without_restarting() {
    let workspace = Workspace::new();
    let skill = workspace.path(".claude/skills/fixture");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\ndescription: Fixture skill\n---\nFixture instructions.\n",
    )
    .unwrap();
    let settings = workspace.path(".claude/settings.json");
    let denied = json!({"permissions":{"deny":["Read", "Write", "Bash", "NotebookEdit",
        "Skill", "Agent", "SendMessage", "TaskStop", "WebSearch"]}});
    std::fs::write(&settings, denied.to_string()).unwrap();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--setting-sources",
            "project",
            "--disallowedTools=Grep",
        ],
    );
    let initialized = stream.control(
        "init",
        json!({"subtype":"initialize","hooks":{
            "UserPromptSubmit":[{"hookCallbackIds":["block-fixture-prompt"]}]
        }}),
    );
    assert_eq!(initialized["subtype"], "success");
    stream.send(json!({"type":"user","message":{"role":"user","content":"Stop before making any model request."}}));
    let callback = stream.until("control_request");
    assert_eq!(callback["request"]["callback_id"], "block-fixture-prompt");
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":callback["request_id"], "response":{"continue":false}
    }}));
    let first = stream.until("system");
    assert_eq!(first["subtype"], "init");
    stream.until("result");

    let mut list_tools = || {
        stream.send(json!({"type":"user","message":{"role":"user","content":"/context"}}));
        let init = loop {
            let event = stream.until("system");
            if event["subtype"] == "init" {
                break event;
            }
        };
        assert_eq!(init["session_id"], first["session_id"]);
        assert_eq!(stream.until("result")["is_error"], false);
        init["tools"].as_array().unwrap().clone()
    };
    let names = [
        "Read",
        "Write",
        "Bash",
        "NotebookEdit",
        "Skill",
        "Agent",
        "SendMessage",
        "TaskStop",
        "WebSearch",
    ];
    let check = |tools: &[Value], allowed| {
        names.iter().all(|name| {
            tools.iter().any(|tool| {
                tool.as_str()
                    .is_some_and(|tool| tool.eq_ignore_ascii_case(name))
            }) == allowed
        })
    };
    let wait_for_tools = |list_tools: &mut dyn FnMut() -> Vec<Value>, allowed| {
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            let tools = list_tools();
            assert!(!tools.iter().any(|tool| {
                tool.as_str()
                    .is_some_and(|tool| tool.eq_ignore_ascii_case("Grep"))
            }));
            if check(&tools, allowed) {
                return;
            }
            assert!(Instant::now() < deadline, "catalog after reload: {tools:?}");
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    assert!(check(&list_tools(), false));
    std::fs::write(&settings, "{}").unwrap();
    wait_for_tools(&mut list_tools, true);
    std::fs::write(&settings, denied.to_string()).unwrap();
    wait_for_tools(&mut list_tools, false);
    stream.finish();
}

#[test]
fn sdk_config_change_audits_idle_file_edits_and_gates_the_live_gateway() {
    let workspace = Workspace::new();
    let project = workspace.path(".claude");
    std::fs::create_dir(&project).unwrap();
    let settings = project.join("settings.json");
    let write = |host: &str, theme: &str| {
        std::fs::write(
            &settings,
            json!({"env":{"ANTHROPIC_BASE_URL":host},"theme":theme}).to_string(),
        )
        .unwrap();
    };
    write("https://api.anthropic.com", "dark");
    let mut stream = PrintStream::offline(
        &workspace,
        &["--no-session-persistence", "--setting-sources", "project"],
    );
    assert_eq!(
        stream.control(
            "init",
            json!({
                "subtype":"initialize",
                "hooks":{"ConfigChange":[
                    {"matcher":"user_settings","hookCallbackIds":["wrong-source"]},
                    {"matcher":"^project_settings$","hookCallbackIds":["config"]}
                ]}
            })
        )["subtype"],
        "success"
    );
    let query = json!({"type":"user","message":{"role":"user","content":"/context"}});
    stream.send(query.clone());
    let initial = stream.until("system");
    assert_eq!(initial["subtype"], "init");
    assert_eq!(initial["served_by_anthropic"], true);
    assert_eq!(stream.until("result")["is_error"], false);

    for (index, (host, theme, block, direct)) in [
        ("https://blocked.invalid", "light", true, true),
        ("https://approved.invalid", "dark", false, false),
    ]
    .into_iter()
    .enumerate()
    {
        write(host, theme);
        let call = stream.event();
        assert_eq!(call["type"], "control_request");
        let request = &call["request"];
        assert_eq!(request["callback_id"], "config");
        assert_eq!(request["tool_use_id"].as_str().unwrap().len(), 36);
        let input = &request["input"];
        assert_eq!(input["hook_event_name"], "ConfigChange");
        assert_eq!(input["session_id"], initial["session_id"]);
        assert_eq!(input["cwd"], json!(workspace.0));
        assert_eq!(input["source"], "project_settings");
        assert_eq!(input["file_path"], json!(settings));
        assert_eq!(input["prompt_id"].as_str().unwrap().len(), 36);
        assert!(input.get("permission_mode").is_none());
        let response = if block {
            json!({"decision":"block","reason":"hidden"})
        } else {
            json!({"continue":false,"systemMessage":"hidden"})
        };
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":call["request_id"],"response":response
        }}));
        let raw = stream.control(
            &format!("settings-{index}"),
            json!({"subtype":"get_settings"}),
        );
        assert_eq!(raw["response"]["effective"]["theme"], theme);
        if !block {
            for attempt in 0..20 {
                stream.send(query.clone());
                let init = stream.until("system");
                assert_eq!(init["subtype"], "init");
                assert_eq!(stream.until("result")["is_error"], false);
                if init["served_by_anthropic"] == direct {
                    break;
                }
                assert!(attempt < 19, "the accepted endpoint was never applied");
                std::thread::sleep(Duration::from_millis(15));
            }
        } else {
            stream.send(query.clone());
            assert_eq!(stream.until("system")["served_by_anthropic"], true);
            assert_eq!(stream.until("result")["is_error"], false);
        }
    }
    stream.finish();
}
