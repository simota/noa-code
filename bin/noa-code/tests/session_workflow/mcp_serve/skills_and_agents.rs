use super::support::trust_mcp_workspace;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::mcp_fixtures::mcp_stdio_initialized_command;
use crate::support::mcp_fixtures::mcp_stdio_request;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::reply_with_usage;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn mcp_serve_invokes_skills_from_the_launch_project() {
    let workspace = Workspace::new();
    let linked = Workspace::new();
    workspace.init_git();
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "--allow-empty",
        "-qm",
        "initial",
    ]);
    workspace.git(&["worktree", "add", "--detach", linked.0.to_str().unwrap()]);

    let mut empty = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], None);
    let catalog = mcp_stdio_request(&mut empty, json!(1), "tools/list", json!({}));
    let specs = catalog["result"]["tools"].as_array().unwrap();
    let skill = specs.iter().find(|tool| tool["name"] == "Skill").unwrap();
    assert_eq!(skill["inputSchema"]["required"], json!(["skill"]));
    assert!(skill["shouldDefer"].is_null());
    empty.finish();

    for (root, name, flags) in [
        (workspace.path(".claude/skills"), "origin", ""),
        (
            workspace.path("config/skills"),
            "personal",
            "user-invocable: false\nmodel: sonnet\n",
        ),
        (
            workspace.path(".claude/skills"),
            "manual",
            "disable-model-invocation: true\n",
        ),
        (linked.path(".claude/skills"), "linked", ""),
    ] {
        let directory = root.join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("SKILL.md"),
            format!("---\ndescription: Fixture\n{flags}---\nPRIVATE FIXTURE BODY $ARGUMENTS\n"),
        )
        .unwrap();
    }
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], None);
    let mut next = 2;
    let mut call = |name: &str, arguments: Value| {
        let reply = mcp_stdio_request(
            &mut stream,
            json!(next),
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        );
        next += 1;
        reply["result"].clone()
    };
    let output = |result: Value| {
        assert!(result["isError"].is_null(), "{result}");
        let text = result["content"][0]["text"].as_str().unwrap();
        serde_json::from_str::<Value>(text).unwrap_or_else(|error| panic!("{text}: {error}"))
    };
    assert_eq!(
        output(call(
            "Skill",
            json!({"skill":" /origin ","args":"one two","extra":true})
        )),
        json!({"success":true,"commandName":"origin"})
    );
    let personal = output(call("Skill", json!({"skill":"personal"})));
    assert_eq!(personal["commandName"], "personal");
    assert!(personal["model"].as_str().unwrap().contains("sonnet"));
    let manual = call("Skill", json!({"skill":"manual"}));
    assert_eq!(manual["isError"], true, "{manual}");
    assert!(
        manual.to_string().contains("disable-model-invocation"),
        "{manual}"
    );
    let invalid = call("Skill", json!({"skill":"origin","args":null}));
    assert_eq!(invalid["isError"], true, "{invalid}");

    assert_eq!(
        output(call("EnterWorktree", json!({"path":linked.0})))["worktreePath"],
        json!(linked.0)
    );
    assert_eq!(
        output(call("Skill", json!({"skill":"origin"})))["commandName"],
        "origin"
    );
    let unavailable = call("Skill", json!({"skill":"linked"}));
    assert_eq!(unavailable["isError"], true, "{unavailable}");
    assert!(
        unavailable.to_string().contains("Unknown skill: linked"),
        "{unavailable}"
    );
    stream.finish();
}

#[test]
fn mcp_serve_skill_shell_requires_workspace_trust_and_permissions() {
    let workspace = Workspace::new();
    let directory = workspace.path(".claude/skills/templated");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("SKILL.md"),
        "---\ndescription: Fixture\nallowed-tools: Bash\n---\nInline !`printf fixture > skill-marker`.\n",
    )
    .unwrap();
    let invoke = |stream: &mut PrintStream, name: &str| {
        mcp_stdio_request(
            stream,
            json!(name),
            "tools/call",
            json!({"name":"Skill","arguments":{"skill":name}}),
        )["result"]
            .clone()
    };
    let mut untrusted = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], None);
    let rejected = invoke(&mut untrusted, "templated");
    assert_eq!(rejected["isError"], true, "{rejected}");
    assert!(rejected.to_string().contains("isn't trusted"), "{rejected}");
    assert!(!workspace.path("skill-marker").exists());
    untrusted.finish();

    std::fs::create_dir_all(workspace.path("config")).unwrap();
    std::fs::write(
        workspace.path("config/.claude.json"),
        json!({"projects":{(workspace.0.to_str().unwrap()):{"hasTrustDialogAccepted":true}}})
            .to_string(),
    )
    .unwrap();
    let mut trusted = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], None);
    let completed = invoke(&mut trusted, "templated");
    assert!(completed["isError"].is_null(), "{completed}");
    assert_eq!(
        serde_json::from_str::<Value>(completed["content"][0]["text"].as_str().unwrap()).unwrap(),
        json!({"success":true,"commandName":"templated","allowedTools":["Bash"]})
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("skill-marker")).unwrap(),
        "fixture"
    );
    trusted.finish();

    std::fs::remove_file(workspace.path("skill-marker")).unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        r#"{"permissions":{"ask":["Skill(templated)"]}}"#,
    )
    .unwrap();
    let mut prompt_required = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], None);
    let rejected = invoke(&mut prompt_required, "templated");
    assert_eq!(rejected["isError"], true, "{rejected}");
    assert!(!workspace.path("skill-marker").exists());
    prompt_required.finish();

    let mut restricted =
        mcp_stdio_initialized_command(&workspace, "2025-06-18", &["--restricted"], None);
    let catalog = mcp_stdio_request(&mut restricted, json!(1), "tools/list", json!({}));
    assert!(
        !catalog["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "Skill")
    );
    restricted.finish();
}

#[test]
fn mcp_serve_forks_skills_through_the_selected_local_subagent() {
    let workspace = Workspace::new();
    let linked = Workspace::new();
    workspace.init_git();
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "--allow-empty",
        "-qm",
        "initial",
    ]);
    workspace.git(&["worktree", "add", "--detach", linked.0.to_str().unwrap()]);
    trust_mcp_workspace(&workspace);
    std::fs::write(workspace.path("fixture.txt"), "ORIGIN DATA").unwrap();
    std::fs::write(linked.path("fixture.txt"), "LINKED DATA").unwrap();
    let directory = workspace.path(".claude/skills/research");
    let agents = workspace.path(".claude/agents");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        directory.join("SKILL.md"),
        "---\ndescription: Fixture\ncontext: fork\nagent: researcher\nmodel: haiku\neffort: low\ndisallowed-tools: Bash\n---\nReview $0. PRIVATE SKILL BODY.\n",
    )
    .unwrap();
    std::fs::write(
        agents.join("researcher.md"),
        "---\nname: researcher\ndescription: Fixture researcher\ntools: [Read, Bash]\nmodel: sonnet\n---\nFIXTURE RESEARCH ROLE.\n",
    )
    .unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("read-fixture", "read", json!({"path":"fixture.txt"}))]),
        reply("Fixture subagent result.", "end_turn"),
    ]);
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], Some(&server));
    let entered = mcp_stdio_request(
        &mut stream,
        json!("worktree"),
        "tools/call",
        json!({"name":"EnterWorktree","arguments":{"path":linked.0}}),
    );
    assert!(entered["result"]["isError"].is_null(), "{entered}");
    let call = |stream: &mut PrintStream| {
        mcp_stdio_request(
            stream,
            json!(1),
            "tools/call",
            json!({"name":"Skill","arguments":{"skill":"research","args":"cache"}}),
        )["result"]
            .clone()
    };
    let result = call(&mut stream);
    assert!(result["isError"].is_null(), "{result}");
    let reply: Value =
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(reply["success"], true);
    assert_eq!(reply["commandName"], "research");
    assert_eq!(reply["status"], "forked");
    let id = reply["agentId"].as_str().unwrap();
    assert_eq!(id.len(), 17);
    assert!(id.starts_with('a') && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(reply["result"], "Fixture subagent result.");
    stream.finish();

    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let request = &requests[0];
    assert_eq!(request["model"], "claude-haiku-5-5");
    assert_eq!(request["output_config"]["effort"], "low");
    assert!(
        request["system"]
            .to_string()
            .contains("FIXTURE RESEARCH ROLE")
    );
    let messages = user_texts(request);
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("Review cache. PRIVATE SKILL BODY."));
    let tools = request["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1, "{tools:?}");
    assert_eq!(tools[0]["name"], "read");
    let tool_context = requests[1]["messages"].to_string();
    assert!(tool_context.contains("LINKED DATA"), "{tool_context}");
    assert!(!tool_context.contains("ORIGIN DATA"), "{tool_context}");

    let body = r#"{"type":"error","error":{"type":"authentication_error","message":"Fixture key expired."}}"#;
    let unauthorized = FakeAnthropic::serving(vec![format!(
        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )]);
    let mut logged_out =
        mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], Some(&unauthorized));
    let auth = call(&mut logged_out);
    assert!(auth["isError"].is_null(), "{auth}");
    let auth: Value = serde_json::from_str(auth["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(auth["status"], "forked");
    assert_ne!(auth["agentId"], reply["agentId"]);
    assert_eq!(auth["result"], "Not logged in · Please run /login");
    logged_out.finish();

    std::fs::write(
        workspace.path("config/settings.json"),
        r#"{"permissions":{"deny":["Agent(researcher)"]}}"#,
    )
    .unwrap();
    let mut blocked = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], Some(&server));
    let result = call(&mut blocked);
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(server.requests().len(), 2);
    blocked.finish();
}

#[test]
fn mcp_serve_runs_local_agents_and_reports_the_final_request_usage() {
    let workspace = Workspace::new();
    workspace.init_git();
    trust_mcp_workspace(&workspace);
    let agents = workspace.path(".claude/agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("reader.md"),
        "---\nname: reader\ndescription: Inspect the fixture\ntools: [Read]\nmodel: sonnet\n---\nFIXTURE AGENT ROLE.\n",
    )
    .unwrap();
    std::fs::write(workspace.path("fixture.txt"), "FIXTURE AGENT DATA").unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("read-fixture", "read", json!({"path":"fixture.txt"}))]),
        reply_with_usage(
            "Fixture agent result.",
            "end_turn",
            json!({"input_tokens":5,"output_tokens":7,"cache_creation_input_tokens":11,"cache_read_input_tokens":13}),
        ),
    ]);
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], Some(&server));
    let list = mcp_stdio_request(&mut stream, json!(1), "tools/list", json!({}));
    let agent = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "Agent")
        .unwrap();
    assert_eq!(agent["aliases"], json!(["Task"]));
    assert_eq!(
        agent["inputSchema"]["required"],
        json!(["description", "prompt"])
    );
    let mut call = |id, name, arguments: Value| {
        mcp_stdio_request(
            &mut stream,
            json!(id),
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        )["result"]
            .clone()
    };
    let payload = |result: Value| {
        assert!(result["isError"].is_null(), "{result}");
        serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let search = payload(call(2, "ToolSearch", json!({"query":"select:Task"})));
    assert_eq!(search["matches"], json!(["Agent"]));
    for (id, args, message) in [
        (
            3,
            json!({"description":"Fixture","prompt":"Read","subagent_type":"missing-agent"}),
            "missing-agent",
        ),
        (
            4,
            json!({"description":"Fixture","prompt":"Read","model":"invalid"}),
            "sonnet",
        ),
    ] {
        let rejected = call(id, "Agent", args);
        assert_eq!(rejected["isError"], true, "{rejected}");
        assert!(rejected.to_string().contains(message), "{rejected}");
    }
    let result = payload(call(
        5,
        "Task",
        json!({
            "description":"Inspect the fixture", "prompt":"Read the fixture.", "subagent_type":"reader",
            "model":"haiku", "effort":"low", "name":"fixture-reader", "run_in_background":true,
        }),
    ));
    assert_eq!(result["status"], "completed");
    assert!(result["agentId"].as_str().unwrap().starts_with('a'));
    assert_eq!(
        result["content"],
        json!([{"type":"text","text":"Fixture agent result."}])
    );
    assert_eq!(result["resolvedModel"], "claude-haiku-5-5");
    assert_eq!(result["totalToolUseCount"], 1);
    assert_eq!(result["totalTokens"], 36);
    assert_eq!(result["usage"]["input_tokens"], 5);
    assert_eq!(result["usage"]["cache_read_input_tokens"], 13);
    assert!(result["totalDurationMs"].is_u64());
    stream.finish();

    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(requests[0]["output_config"]["effort"], "low");
    assert!(
        requests[0]["system"]
            .to_string()
            .contains("FIXTURE AGENT ROLE")
    );
    assert_eq!(requests[0]["tools"].as_array().unwrap().len(), 1);
    assert!(
        requests[1]["messages"]
            .to_string()
            .contains("FIXTURE AGENT DATA")
    );
}
