use crate::support::cli::noa_code;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn sdk_registration_uses_the_working_directory_and_only_launch_approved_roots() {
    let workspace = Workspace::new();
    for path in [
        "primary/child",
        "approved/child",
        "outside/child",
        "settings-only/child",
    ] {
        std::fs::create_dir_all(workspace.path(path)).unwrap();
    }
    std::os::unix::fs::symlink(workspace.path("outside"), workspace.path("primary/escape"))
        .unwrap();
    std::fs::write(workspace.path("primary/file"), "plain file").unwrap();
    let requests = [
        ("primary", "child"),
        ("duplicate", "child"),
        ("launched", "../approved/child"),
        ("settings", "../settings-only/child"),
        ("escaped", "escape/child"),
        ("file", "file"),
        ("missing", "missing"),
    ];
    let mut input = String::new();
    for (id, directory) in requests {
        let request = json!({
            "type": "control_request", "request_id": id,
            "request": {"subtype": "register_repo_root", "directory": directory},
        });
        input.push_str(&format!("{request}\n"));
    }
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.path("primary").to_str().unwrap(),
            "--add-dir",
            "../approved",
            "--settings",
            r#"{"permissions":{"additionalDirectories":["../settings-only"]}}"#,
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ],
        &input,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let responses = serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter::<Value>()
        .map(|value| value.unwrap()["response"].clone())
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), requests.len());
    assert_eq!(
        responses[0]["response"]["directory"],
        json!(workspace.path("primary/child"))
    );
    assert_eq!(
        responses[2]["response"]["directory"],
        json!(workspace.path("approved/child"))
    );
    for (index, diagnostic) in [
        (1, "already a registered working directory"),
        (3, "is not a subdirectory"),
        (4, "is not a subdirectory"),
        (5, "is not a directory"),
        (6, "could not be resolved"),
    ] {
        assert_eq!(responses[index]["request_id"], requests[index].0);
        assert_eq!(responses[index]["subtype"], "error");
        assert!(
            responses[index]["error"]
                .as_str()
                .unwrap()
                .contains(diagnostic)
        );
    }
}

#[test]
fn sdk_directory_added_callbacks_follow_successful_registration() {
    let workspace = Workspace::new();
    for directory in ["direct", "reloaded"] {
        std::fs::create_dir(workspace.path(directory)).unwrap();
    }
    let mut stream = PrintStream::offline(&workspace, &["--no-session-persistence"]);
    let initialized = stream.control(
        "init",
        json!({
            "subtype":"initialize",
            "hooks":{"DirectoryAdded":[
                {"matcher":"^register_repo_root$","hookCallbackIds":["added"]},
                {"matcher":"slash_command","hookCallbackIds":["other"]}
            ]}
        }),
    );
    assert_eq!(initialized["response"]["hooks_applied"], true);

    for (name, reload) in [("direct", false), ("reloaded", true)] {
        let directory = workspace.path(name);
        stream.send(
            json!({"type":"control_request","request_id":name,"request":{
                "subtype":"register_repo_root","directory":directory,"reload_plugins":reload
            }}),
        );
        let acknowledgement = loop {
            let event = stream.event();
            if matches!(
                event["type"].as_str(),
                Some("control_request" | "control_response")
            ) {
                break event;
            }
        };
        assert_eq!(
            acknowledgement["type"], "control_response",
            "{acknowledgement}"
        );
        assert_eq!(
            acknowledgement["response"],
            json!({
                "subtype":"success","request_id":name,"response":{"directory":directory}
            })
        );
        let callback = stream.until("control_request");
        let request = &callback["request"];
        let input = &request["input"];
        assert_eq!(request["subtype"], "hook_callback");
        assert_eq!(request["callback_id"], "added");
        assert_eq!(request["tool_use_id"].as_str().unwrap().len(), 36);
        assert_eq!(input["hook_event_name"], "DirectoryAdded");
        assert_eq!(input["source"], "register_repo_root");
        assert_eq!(input["directory"], json!(directory));
        assert_eq!(input["cwd"], json!(workspace.0));
        assert_eq!(input["session_id"].as_str().unwrap().len(), 36);
        assert!(
            input["transcript_path"]
                .as_str()
                .unwrap()
                .ends_with(".jsonl")
        );
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":callback["request_id"],"response":{
                "continue":false,"systemMessage":"Fixture SDK directory diagnostic"
            }
        }}));
    }

    stream.send(
        json!({"type":"control_request","request_id":"duplicate","request":{
            "subtype":"register_repo_root","directory":"direct"
        }}),
    );
    let event = stream.event();
    assert_eq!(event["type"], "control_response", "{event}");
    assert_eq!(event["response"]["request_id"], "duplicate");
    assert_eq!(event["response"]["subtype"], "error");
    stream.finish();
}

#[test]
fn sdk_registration_reloads_plugin_commands_and_keeps_startup_mcp_connections() {
    let workspace = Workspace::new();
    let plugin = workspace.path("plugin");
    let manifest = plugin.join(".claude-plugin/plugin.json");
    for dir in [
        "primary/plain",
        "primary/registered",
        "primary/later",
        "plugin/.claude-plugin",
    ] {
        std::fs::create_dir_all(workspace.path(dir)).unwrap();
    }
    std::fs::write(plugin.join("stdio.sh"), MCP_STDIO_FIXTURE).unwrap();
    let connected =
        |name: &str| json!({"command":"sh","args":["${CLAUDE_PLUGIN_ROOT}/stdio.sh",name]});
    let configure = |name: &str, mcp: Value| {
        std::fs::write(
            &manifest,
            json!({
                "name":"register-fixture", "commands":{name:{"content":"Inspect the fixture."}},
                "hooks":{"UserPromptExpansion":[{"matcher":"^register-fixture:","hooks":[
                    {"type":"command","command":"cat > expansion.json; exit 2"}
                ]}]}, "mcpServers":mcp
            })
            .to_string(),
        )
        .unwrap();
    };
    configure(
        "before",
        json!({"keep":connected("keep"),"before":connected("before")}),
    );
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--cwd",
            workspace.path("primary").to_str().unwrap(),
            "--plugin-dir",
            plugin.to_str().unwrap(),
            "--no-session-persistence",
        ],
    );
    for name in ["before", "keep"] {
        let reply = stream.control(name, json!({"subtype":"mcp_reconnect","serverName":format!("plugin:register-fixture:{name}")}));
        assert_eq!(reply["subtype"], "success", "{reply}");
    }
    let mcp_status = |stream: &mut PrintStream, id| {
        stream.control(id, json!({"subtype":"mcp_status"}))["response"]["mcpServers"].clone()
    };
    let initial = mcp_status(&mut stream, "status-initial");
    assert_eq!(initial.as_array().unwrap().len(), 2);
    assert_eq!(initial[1]["name"], "plugin:register-fixture:keep");
    assert_eq!(initial[1]["status"], "connected");
    configure(
        "after",
        json!({"keep":{"command":plugin.join("missing")},"after":connected("after")}),
    );

    let missing = stream.control(
        "missing",
        json!({"subtype":"register_repo_root",
        "directory":"missing","reload_plugins":true}),
    );
    assert_eq!(missing["subtype"], "error");
    let plain = stream.control(
        "plain",
        json!({"subtype":"register_repo_root","directory":"plain","reload_plugins":0}),
    );
    assert_eq!(
        plain["response"]["directory"],
        json!(workspace.path("primary/plain"))
    );
    assert_eq!(mcp_status(&mut stream, "status-plain"), initial);

    let registered = stream.control(
        "register",
        json!({"subtype":"register_repo_root",
        "directory":"registered","reload_plugins":true}),
    );
    assert_eq!(registered["subtype"], "success", "{registered}");
    assert_eq!(
        registered["response"],
        json!({"directory":workspace.path("primary/registered")})
    );
    let extended = mcp_status(&mut stream, "status-register");
    assert_eq!(extended.as_array().unwrap().len(), 3);
    assert_eq!(extended[0]["name"], "plugin:register-fixture:after");
    assert_eq!(extended[1], initial[0]);
    assert_eq!(extended[2], initial[1]);

    stream
        .send(json!({"type":"user","message":{"role":"user","content":"/register-fixture:after"}}));
    assert_eq!(stream.until("result")["num_turns"], 0);
    let invocation: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("primary/expansion.json")).unwrap())
            .unwrap();
    assert_eq!(invocation["command_name"], "register-fixture:after");

    configure(
        "latest",
        json!({"keep":{"command":plugin.join("missing")},"latest":connected("latest")}),
    );
    let later = stream.control(
        "later",
        json!({"subtype":"register_repo_root",
        "directory":"later","reload_plugins":"false"}),
    );
    assert_eq!(later["subtype"], "success", "{later}");
    let updated = mcp_status(&mut stream, "status-later");
    assert_eq!(updated.as_array().unwrap().len(), 3);
    assert_eq!(updated[0], initial[0]);
    assert_eq!(updated[1], initial[1]);
    assert_eq!(updated[2]["name"], "plugin:register-fixture:latest");

    let refreshed = stream.control("reload", json!({"subtype":"reload_plugins"}));
    let refreshed = &refreshed["response"]["mcpServers"];
    assert_eq!(refreshed.as_array().unwrap().len(), 2);
    assert_eq!(refreshed[0]["name"], "plugin:register-fixture:keep");
    assert_eq!(refreshed[0]["status"], "failed");
    assert_eq!(refreshed[1]["name"], "plugin:register-fixture:latest");
    stream.finish();
}

#[test]
fn sdk_registration_reloads_project_instructions_with_the_selected_sources() {
    let workspace = Workspace::new();
    workspace.init_git();
    std::fs::create_dir_all(workspace.path("child/.claude/rules")).unwrap();
    for (path, body) in [
        ("CLAUDE.md", "primary instructions"),
        ("child/CLAUDE.md", "child instructions"),
        ("child/CLAUDE.local.md", "excluded local scope"),
        ("child/.claude/rules/global.md", "global rule"),
        (
            "child/.claude/rules/conditional.md",
            "---\npaths: [src/**]\n---\nconditional rule",
        ),
    ] {
        std::fs::write(workspace.path(path), body).unwrap();
    }
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--trust-project-instructions",
            "--setting-sources",
            "project",
            "--settings",
            r#"{"env":{"CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD":"1"}}"#,
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ],
        concat!(
            r#"{"type":"user","message":{"role":"user","content":"/context all"}}"#,
            "\n",
            r#"{"type":"control_request","request_id":"reload","request":{"subtype":"register_repo_root","directory":"child","reload_claude_md":true}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"/context all"}}"#,
            "\n",
        ),
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let frames = serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter::<Value>()
        .map(Result::unwrap)
        .collect::<Vec<_>>();
    let replies = frames
        .iter()
        .filter(|value| value["type"] == "result")
        .collect::<Vec<_>>();
    let before = replies[0]["result"].as_str().unwrap();
    let after = replies[1]["result"].as_str().unwrap();
    assert!(!before.contains("/child/CLAUDE.md"));
    assert!(
        after.contains(workspace.path("child/CLAUDE.md").to_str().unwrap()),
        "{after}"
    );
    assert!(
        after.contains(
            workspace
                .path("child/.claude/rules/global.md")
                .to_str()
                .unwrap()
        ),
        "{after}"
    );
    assert!(!after.contains("CLAUDE.local.md"));
    assert!(!after.contains("conditional.md"));
    assert!(frames.iter().any(|value| {
        value["type"] == "control_response"
            && value["response"]["request_id"] == "reload"
            && value["response"]["subtype"] == "success"
    }));
}

#[test]
fn local_settings_from_a_git_root_take_precedence_over_legacy_subdirectory_settings() {
    let workspace = Workspace::new();
    workspace.init_git();
    let cwd = workspace.path("subdirectory");
    std::fs::create_dir_all(cwd.join(".claude")).unwrap();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    std::fs::write(
        cwd.join(".claude/settings.local.json"),
        r#"{"permissions":{"defaultMode":"plan"}}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.path(".claude/settings.local.json"),
        r#"{"permissions":{"defaultMode":"acceptEdits","additionalDirectories":[".."]}}"#,
    )
    .unwrap();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            cwd.to_str().unwrap(),
            "--setting-sources",
            "local",
            "--output-format",
            "stream-json",
            "--verbose",
            "/context",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let (stdout, _) = text(&output);
    let init: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    assert_eq!(init["permissionMode"], "acceptEdits");
    assert_eq!(
        init["additional_directories"],
        json!([workspace.0.canonicalize().unwrap()])
    );
}

#[test]
fn print_add_dir_merges_trusted_settings_and_flags_without_invalid_or_duplicate_paths() {
    let workspace = Workspace::new();
    for name in ["primary", "extra", "configured", "other", "untrusted"] {
        std::fs::create_dir(workspace.path(name)).unwrap();
    }
    std::fs::create_dir(workspace.path("primary/.claude")).unwrap();
    std::fs::write(
        workspace.path("primary/.claude/settings.json"),
        r#"{"permissions":{"additionalDirectories":["../untrusted"]}}"#,
    )
    .unwrap();
    std::fs::write(workspace.path("file.txt"), "not a directory").unwrap();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.path("primary").to_str().unwrap(),
            "--settings",
            r#"{"permissions":{"additionalDirectories":["../configured"]}}"#,
            "--add-dir",
            "../extra",
            "../missing",
            "../file.txt",
            "--add-dir",
            "../other",
            "../extra",
            ".",
            "--output-format",
            "stream-json",
            "--verbose",
            "/context",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let (stdout, _) = text(&output);
    let init: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    assert_eq!(
        init["additional_directories"],
        json!([
            workspace.path("configured"),
            workspace.path("extra"),
            workspace.path("other")
        ])
    );
}

#[test]
fn print_dangerously_skip_permissions_respects_a_settings_lock() {
    let workspace = Workspace::new();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--settings",
            r#"{"permissions":{"disableBypassPermissionsMode":"disable"}}"#,
            "--dangerously-skip-permissions",
            "/context",
        ],
        "",
    );
    assert!(!output.status.success());
    assert!(
        text(&output)
            .1
            .contains("bypassPermissions is disabled by Claude Code settings")
    );
}
