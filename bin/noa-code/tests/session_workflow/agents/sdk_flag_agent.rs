use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn sdk_apply_flag_agent_switches_models_and_hooks_and_rejects_unknown_names_atomically() {
    let workspace = Workspace::new();
    let agents = json!({
        "reviewer":{
            "description":"Review fixture","prompt":"Review incoming work.","model":"haiku",
            "tools":["Read"],
            "hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"cat >> reviewer.json; exit 2"}]}]}
        },
        "scout":{
            "description":"Scout fixture","prompt":"Explore incoming work.","model":"inherit",
            "hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"cat >> scout.json; exit 2"}]}]}
        }
    })
    .to_string();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--agents",
            &agents,
            "--settings",
            r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"cat >> baseline.json; exit 2"}]}]}}"#,
        ],
    );
    let patch = |stream: &mut PrintStream, id: &str, settings| {
        stream.control(
            id,
            json!({"subtype":"apply_flag_settings","settings":settings}),
        )
    };
    let settings = |stream: &mut PrintStream| {
        stream.control("get", json!({"subtype":"get_settings"}))["response"].clone()
    };
    let prompt = |stream: &mut PrintStream, text| {
        stream.send(json!({"type":"user","message":{"role":"user","content":text}}));
        assert_eq!(stream.until("result")["num_turns"], 0);
    };
    let read = |name| std::fs::read_to_string(workspace.path(name)).unwrap();
    let initial = settings(&mut stream);

    let first = patch(&mut stream, "reviewer", json!({"agent":"reviewer"}));
    assert_eq!(first["subtype"], "success", "{first}");
    let selected = settings(&mut stream);
    assert_eq!(selected["applied"]["model"], "claude-haiku-5-5");
    assert_eq!(selected["effective"]["agent"], "reviewer");
    prompt(&mut stream, "Review this fixture.");
    let reviewer = read("reviewer.json");
    assert!(reviewer.contains("Review this fixture."));
    let context = |stream: &mut PrintStream| {
        let response = stream.control(
            "context",
            json!({"subtype":"get_context_usage","detail":"summary"}),
        );
        assert_eq!(response["subtype"], "success");
        response["response"]["categories"].clone()
    };
    let tokens = |categories: &Value, id: &str| {
        categories
            .as_array()
            .unwrap()
            .iter()
            .find(|category| category["id"] == id)
            .unwrap()["tokens"]
            .as_u64()
            .unwrap()
    };
    let reviewer_context = context(&mut stream);

    let invalid = patch(
        &mut stream,
        "missing",
        json!({"agent":"missing","model":"sonnet"}),
    );
    assert_eq!(invalid["subtype"], "error");
    assert_eq!(invalid["error"], "Agent \"missing\" not found");
    assert_eq!(settings(&mut stream), selected);

    let second = patch(&mut stream, "scout", json!({"agent":"scout"}));
    assert_eq!(second["subtype"], "success", "{second}");
    assert_eq!(
        settings(&mut stream)["applied"]["model"],
        initial["applied"]["model"]
    );
    prompt(&mut stream, "Explore this fixture.");
    let scout = read("scout.json");
    assert!(scout.contains("Explore this fixture."));
    assert_eq!(read("reviewer.json"), reviewer);
    let scout_context = context(&mut stream);
    assert!(tokens(&reviewer_context, "system_tools") < tokens(&scout_context, "system_tools"));

    let cleared = patch(&mut stream, "clear", json!({"agent":null}));
    assert_eq!(cleared["subtype"], "success", "{cleared}");
    prompt(&mut stream, "Use the normal profile.");
    let current = settings(&mut stream);
    assert_eq!(current["applied"]["model"], initial["applied"]["model"]);
    assert_eq!(current["effective"]["agent"], Value::Null);
    assert_eq!(read("scout.json"), scout);
    assert!(read("baseline.json").contains("Use the normal profile."));
    assert!(
        tokens(&scout_context, "system_prompt") < tokens(&context(&mut stream), "system_prompt")
    );
    stream.finish();
}

#[test]
fn sdk_apply_flag_agent_switches_memory_and_file_tools_with_the_profile() {
    let workspace = Workspace::new();
    let project = workspace.path("project-memory");
    let reviewer = workspace.path(".claude/agent-memory-local/reviewer");
    let scout = workspace.path("config/agent-memory/scout");
    for (path, lines) in [(&project, 40), (&reviewer, 1), (&scout, 190)] {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(
            path.join("MEMORY.md"),
            "Remember this durable fixture preference.\n".repeat(lines),
        )
        .unwrap();
    }
    let agents = json!({
        "reviewer":{"description":"Review","prompt":"Review the fixture.",
            "memory":"local","tools":["Grep"],"disallowedTools":["Edit"]},
        "scout":{"description":"Scout","prompt":"Review the fixture.",
            "memory":"user","tools":["Glob"]}
    })
    .to_string();
    let settings = json!({"autoMemoryEnabled":true,"autoMemoryDirectory":project}).to_string();
    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &[
            "--no-session-persistence",
            "--agents",
            &agents,
            "--settings",
            &settings,
        ],
        &[("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "0")],
    );
    let initialized = stream.control("initialize", json!({"subtype":"initialize"}));
    assert_eq!(initialized["subtype"], "success", "{initialized}");

    let inspect = |stream: &mut PrintStream| {
        stream.send(json!({"type":"user","message":{"role":"user","content":"/context"}}));
        let init = loop {
            let event = stream.until("system");
            if event["subtype"] == "init" {
                break event;
            }
        };
        assert_eq!(stream.until("result")["num_turns"], 0);
        let usage = stream.control(
            "usage",
            json!({"subtype":"get_context_usage","detail":"summary"}),
        );
        assert_eq!(usage["subtype"], "success", "{usage}");
        let tokens = usage["response"]["categories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|category| category["id"] == "system_prompt")
            .unwrap()["tokens"]
            .as_u64()
            .unwrap();
        let mut tools = init["tools"].as_array().unwrap().clone();
        tools.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
        (tools, tokens)
    };
    let select = |stream: &mut PrintStream, agent: Value| {
        stream.control(
            "select",
            json!({"subtype":"apply_flag_settings","settings":{"agent":agent}}),
        )
    };

    let baseline = inspect(&mut stream);
    assert_eq!(select(&mut stream, json!("reviewer"))["subtype"], "success");
    let first = inspect(&mut stream);
    assert_eq!(json!(first.0), json!(["Grep", "Read", "Write"]));
    assert_eq!(select(&mut stream, json!("scout"))["subtype"], "success");
    let second = inspect(&mut stream);
    assert_eq!(json!(second.0), json!(["Edit", "Glob", "Read", "Write"]));
    assert!(second.1 > first.1 + 500, "{first:?} {second:?}");
    assert_eq!(select(&mut stream, json!("unknown"))["subtype"], "error");
    assert_eq!(inspect(&mut stream), second);
    assert_eq!(select(&mut stream, Value::Null)["subtype"], "success");
    assert_eq!(inspect(&mut stream), baseline);
    stream.finish();
}

#[test]
fn sdk_apply_flag_agent_updates_reported_model_while_waiting_for_the_next_turn() {
    let workspace = Workspace::new();
    let agents = r#"{"reviewer":{"description":"Review","prompt":"Review.","model":"haiku","hooks":{
        "UserPromptSubmit":[{"hooks":[{"type":"command","command":"cat > review.json"}]}]
    }}}"#;
    let mut stream = PrintStream::offline(
        &workspace,
        &["--no-session-persistence", "--agents", agents],
    );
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
        json!({"subtype":"apply_flag_settings","settings":{"agent":"reviewer"}}),
    );
    assert_eq!(applied["subtype"], "success", "{applied}");
    let settings = stream.control("settings", json!({"subtype":"get_settings"}));
    assert_eq!(settings["response"]["applied"]["model"], "claude-haiku-5-5");
    complete(&mut stream, first);
    assert!(!workspace.path("review.json").exists());

    let next = submit(&mut stream, "Next turn");
    complete(&mut stream, next);
    let input = std::fs::read(workspace.path("review.json")).unwrap();
    let input: Value = serde_json::from_slice(&input).unwrap();
    assert_eq!(input["prompt"], "Next turn");
    stream.finish();
}

#[test]
fn sdk_apply_flag_agent_keeps_an_explicit_launch_model() {
    let workspace = Workspace::new();
    let agents = r#"{"reviewer":{"description":"Review","prompt":"Review.","model":"haiku"}}"#;
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--agents",
            agents,
            "--model",
            "sonnet",
        ],
    );
    let applied = stream.control(
        "apply",
        json!({"subtype":"apply_flag_settings","settings":{"agent":"reviewer"}}),
    );
    assert_eq!(applied["subtype"], "success", "{applied}");
    let settings = stream.control("settings", json!({"subtype":"get_settings"}));
    assert_eq!(settings["response"]["effective"]["agent"], "reviewer");
    assert_eq!(
        settings["response"]["applied"]["model"],
        "claude-sonnet-5-5"
    );
    stream.finish();
}

#[test]
fn sdk_apply_flag_agent_null_leaves_the_launch_agent_in_the_settings_layer_only() {
    let workspace = Workspace::new();
    let agents = r#"{"reviewer":{"description":"Review","prompt":"Review.","model":"sonnet","hooks":{
        "UserPromptSubmit":[{"hooks":[{"type":"command","command":"cat >> reviewer.json"}]}]
    }}}"#;
    let settings = r#"{"agent":"reviewer","hooks":{"UserPromptSubmit":[
        {"hooks":[{"type":"command","command":"cat >> baseline.json; exit 2"}]}
    ]}}"#;
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--agents",
            agents,
            "--settings",
            settings,
        ],
    );
    let prompt = |stream: &mut PrintStream, content| {
        stream.send(json!({"type":"user","message":{"role":"user","content":content}}));
        assert_eq!(stream.until("result")["num_turns"], 0);
    };
    prompt(&mut stream, "Launch agent is active.");
    let profile = workspace.path("reviewer.json");
    let original = std::fs::read_to_string(&profile).unwrap();
    assert!(original.contains("Launch agent is active."));

    let cleared = stream.control(
        "clear",
        json!({"subtype":"apply_flag_settings","settings":{"agent":null}}),
    );
    assert_eq!(cleared["subtype"], "success", "{cleared}");
    prompt(&mut stream, "Launch agent is gone.");
    assert_eq!(std::fs::read_to_string(profile).unwrap(), original);
    let current = stream.control("settings", json!({"subtype":"get_settings"}));
    assert_eq!(current["response"]["effective"]["agent"], "reviewer");
    assert_eq!(current["response"]["applied"]["model"], "claude-sonnet-5-5");
    stream.finish();
}

#[test]
fn sdk_apply_flag_agent_does_not_run_workspace_hooks_with_instruction_trust() {
    let workspace = Workspace::new();
    workspace.init_git();
    std::fs::create_dir_all(workspace.path(".claude/agents")).unwrap();
    std::fs::write(
        workspace.path(".claude/agents/reviewer.md"),
        concat!(
            "---\nname: reviewer\ndescription: Review fixture\n",
            r#"hooks: {"UserPromptSubmit":[{"hooks":[{"type":"command","command":"touch workspace-hook"}]}]}"#,
            "\n---\nReview the fixture."
        ),
    )
    .unwrap();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--setting-sources",
            "project",
            "--trust-project-instructions",
            "--settings",
            r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"exit 2"}]}]}}"#,
        ],
    );
    let selected = stream.control(
        "select",
        json!({"subtype":"apply_flag_settings","settings":{"agent":"reviewer"}}),
    );
    assert_eq!(selected["subtype"], "success", "{selected}");
    stream.send(json!({"type":"user","message":{"role":"user","content":"Review this fixture."}}));
    assert_eq!(stream.until("result")["num_turns"], 0);
    assert!(!workspace.path("workspace-hook").exists());
    stream.finish();
}

#[test]
fn sdk_workspace_agent_hooks_use_only_the_agents_recorded_repository_trust() {
    for (trust_location, acceptance, runs) in [
        ("repo", json!(true), true),
        ("parent", json!(true), false),
        ("nested", json!(true), false),
        ("repo", json!("true"), false),
    ] {
        let workspace = Workspace::new();
        workspace.init_git();
        let nested = workspace.path("nested");
        std::fs::create_dir_all(nested.join(".claude/agents")).unwrap();
        std::fs::create_dir_all(workspace.path("config")).unwrap();
        std::fs::write(
            nested.join(".claude/agents/reviewer.md"),
            r#"---
name: reviewer
description: Review fixture
hooks:
  UserPromptSubmit:
    - hooks:
        - type: command
          command: >-
            cat >
            workspace-hook.json
---
Review the fixture.
"#,
        )
        .unwrap();
        let accepted = match trust_location {
            "repo" => workspace.0.as_path(),
            "parent" => workspace.0.parent().unwrap(),
            _ => nested.as_path(),
        };
        let global = json!({"projects":{(accepted.to_str().unwrap()):{"hasTrustDialogAccepted":acceptance}}});
        std::fs::write(workspace.path("config/.claude.json"), global.to_string()).unwrap();
        let mut stream = PrintStream::offline(
            &workspace,
            &[
                "--no-session-persistence",
                "--cwd",
                nested.to_str().unwrap(),
                "--setting-sources",
                "project",
                "--settings",
                r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"exit 2"}]}]}}"#,
            ],
        );
        let selected = stream.control(
            "select",
            json!({"subtype":"apply_flag_settings","settings":{"agent":"reviewer"}}),
        );
        assert_eq!(selected["subtype"], "success", "{selected}");
        stream.send(
            json!({"type":"user","message":{"role":"user","content":"Review this fixture."}}),
        );
        assert_eq!(stream.until("result")["num_turns"], 0);
        assert_eq!(
            std::fs::read(nested.join("workspace-hook.json"))
                .ok()
                .map(|bytes| serde_json::from_slice::<Value>(&bytes).unwrap()["prompt"].clone()),
            runs.then(|| json!("Review this fixture.")),
            "{trust_location}"
        );
        stream.finish();
    }
}
