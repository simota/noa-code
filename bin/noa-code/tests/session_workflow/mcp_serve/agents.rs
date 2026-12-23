use super::support::trust_mcp_workspace;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::mcp_fixtures::mcp_stdio_initialized_command;
use crate::support::mcp_fixtures::mcp_stdio_request;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Command;

#[test]
fn mcp_serve_lists_and_resumes_only_agents_in_its_own_session() {
    let workspace = Workspace::new();
    std::fs::create_dir_all(workspace.path("config")).unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        r#"{"permissions":{"ask":["Read"]}}"#,
    )
    .unwrap();
    std::fs::write(workspace.path("local.txt"), "CONTENT REQUIRING APPROVAL").unwrap();
    let server = FakeAnthropic::serving(vec![
        reply("FIRST AGENT RESPONSE", "end_turn"),
        tool_batch([("check-file", "read", json!({"path":"local.txt"}))]),
        reply("FIRST FOLLOWUP RESPONSE", "end_turn"),
        reply("SECOND AGENT RESPONSE", "end_turn"),
        reply("SECOND FOLLOWUP RESPONSE", "end_turn"),
    ]);
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], Some(&server));
    let catalog = mcp_stdio_request(&mut stream, json!(1), "tools/list", json!({}));
    let tools = catalog["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "SendMessage"));
    let list = tools
        .iter()
        .find(|tool| tool["name"] == "ListAgents")
        .unwrap();
    assert_eq!(list["aliases"], json!(["ListPeers"]));
    let mut sequence = 1;
    let mut call = |stream: &mut PrintStream, tool, arguments: Value| {
        sequence += 1;
        mcp_stdio_request(
            stream,
            json!(sequence),
            "tools/call",
            json!({"name":tool, "arguments":arguments}),
        )
    };
    let payload = |reply: Value| {
        assert!(reply["result"]["isError"].is_null(), "{reply}");
        serde_json::from_str::<Value>(reply["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()
    };
    let list = payload(call(&mut stream, "ListPeers", json!({"q":"ignored"})));
    assert_eq!(
        list,
        json!({"listing":"No reachable agents.","sections":[],"notes":[]})
    );
    let search = payload(call(
        &mut stream,
        "ToolSearch",
        json!({"query":"select:ListPeers,SendMessage"}),
    ));
    assert_eq!(search["matches"], json!(["ListAgents", "SendMessage"]));
    let cursor = payload(call(&mut stream, "ListAgents", json!({"cursor":"invalid"})));
    assert_eq!(cursor["notes"][0]["kind"], "cursor_not_valid");
    let empty_cursor = payload(call(&mut stream, "ListAgents", json!({"cursor":" "})));
    assert_eq!(empty_cursor, list);
    let unknown = payload(call(
        &mut stream,
        "SendMessage",
        json!({"to":"reviewer","notify_when_idle":true}),
    ));
    assert_eq!(unknown["success"], false);
    assert!(
        unknown["message"]
            .as_str()
            .unwrap()
            .contains("No agent named 'reviewer'")
    );
    for arguments in [
        json!({"to":"reviewer"}),
        json!({"to":"reviewer\nother","message":"Check"}),
        json!({"to":"reviewer@team","message":"Check"}),
        json!({"to":"reviewer","message":{"type":"message","content":"Check"}}),
    ] {
        let reply = call(&mut stream, "SendMessage", arguments);
        assert_eq!(reply["result"]["isError"], true, "{reply}");
    }
    let main = payload(call(
        &mut stream,
        "SendMessage",
        json!({"to":" Main ", "message":"Check"}),
    ));
    assert_eq!(
        main,
        json!({"success":false,"message":"You are the main conversation — \"main\" addresses you. Send to a named agent instead."}),
    );
    assert!(server.requests().is_empty());

    let launch = |prompt| {
        json!({
            "description":"Fixture review", "prompt":prompt, "name":"reviewer",
        })
    };
    let first = payload(call(&mut stream, "Agent", launch("First fixture input.")));
    let first_id = first["agentId"].as_str().unwrap();
    let list = payload(call(&mut stream, "ListAgents", json!({})));
    assert_eq!(list["sections"][0]["rows"][0]["name"], "reviewer");
    assert_eq!(list["sections"][0]["rows"][0]["ref"], first_id);
    let resumed = payload(call(
        &mut stream,
        "SendMessage",
        json!({"to":"reviewer", "message":"Continue the first review."}),
    ));
    assert_eq!(resumed["success"], true);
    assert_eq!(resumed["agentId"], first_id);
    assert!(
        resumed["message"]
            .as_str()
            .unwrap()
            .contains("FIRST FOLLOWUP RESPONSE")
    );

    let second = payload(call(&mut stream, "Agent", launch("Second fixture input.")));
    assert_ne!(second["agentId"], first_id);
    let ambiguous = payload(call(
        &mut stream,
        "SendMessage",
        json!({"to":"reviewer", "message":"Do not send."}),
    ));
    assert_eq!(ambiguous["success"], false);
    assert!(
        ambiguous["message"]
            .as_str()
            .unwrap()
            .contains("Multiple agents")
    );
    let resumed = payload(call(
        &mut stream,
        "SendMessage",
        json!({"to":format!("reviewer [{first_id}]"), "message":"Finish the first review."}),
    ));
    assert_eq!(resumed["success"], true);
    assert_eq!(resumed["agentId"], first_id);
    assert!(
        resumed["message"]
            .as_str()
            .unwrap()
            .contains("SECOND FOLLOWUP RESPONSE")
    );
    stream.finish();

    let mut other = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], Some(&server));
    let absent = payload(call(
        &mut other,
        "SendMessage",
        json!({"to":first_id,"message":"This is a different session."}),
    ));
    assert_eq!(absent["success"], false);
    other.finish();

    let requests = server.requests();
    assert_eq!(requests.len(), 5, "{requests:?}");
    assert_eq!(user_texts(&requests[1]).len(), 2);
    assert!(user_texts(&requests[1])[1].contains("Continue the first review."));
    let permission_feedback = requests[2]["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(permission_feedback["content"][0]["is_error"], true);
    assert!(
        !permission_feedback
            .to_string()
            .contains("CONTENT REQUIRING APPROVAL")
    );
    assert_eq!(user_texts(&requests[3]).len(), 1);
    assert!(user_texts(&requests[3])[0].contains("Second fixture input."));
    assert_eq!(user_texts(&requests[4]).len(), 3);
    assert!(user_texts(&requests[4])[2].contains("Finish the first review."));
    assert!(
        requests[4]["messages"]
            .to_string()
            .contains("FIRST AGENT RESPONSE")
    );
    assert!(
        !requests[4]["messages"]
            .to_string()
            .contains("Second fixture input.")
    );
}

#[test]
fn mcp_serve_agent_messaging_applies_noninteractive_permissions() {
    let workspace = Workspace::new();
    std::fs::create_dir_all(workspace.path("config")).unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        r#"{"permissions":{"ask":["SendMessage"],"deny":["ListAgents"]}}"#,
    )
    .unwrap();
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], None);
    let catalog = mcp_stdio_request(&mut stream, json!(1), "tools/list", json!({}));
    let tools = catalog["result"]["tools"].as_array().unwrap();
    assert!(!tools.iter().any(|tool| tool["name"] == "ListAgents"));
    assert!(tools.iter().any(|tool| tool["name"] == "SendMessage"));
    let denied = mcp_stdio_request(
        &mut stream,
        json!(2),
        "tools/call",
        json!({"name":"ListPeers","arguments":{}}),
    );
    assert_eq!(denied["error"]["code"], -32602);
    let ask = mcp_stdio_request(
        &mut stream,
        json!(3),
        "tools/call",
        json!({"name":"SendMessage","arguments":{"to":"unknown","message":"Fixture"}}),
    );
    assert_eq!(ask["result"]["isError"], true, "{ask}");
    stream.finish();
}

#[test]
fn mcp_serve_runs_agent_in_a_trusted_isolated_worktree() {
    let workspace = Workspace::new();
    workspace.init_git();
    std::fs::write(workspace.path("fixture.txt"), "CHECKED IN FIXTURE").unwrap();
    workspace.git(&["add", "fixture.txt"]);
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "initial",
    ]);
    std::fs::write(
        workspace.path("fixture.txt"),
        "OUTSIDE THE ISOLATED WORKTREE",
    )
    .unwrap();
    let gateway = FakeAnthropic::serving(vec![
        tool_batch([("read-isolated", "read", json!({"path":"fixture.txt"}))]),
        reply("Isolated fixture complete.", "end_turn"),
    ]);
    let call = |stream: &mut PrintStream| {
        mcp_stdio_request(
            stream,
            json!(1),
            "tools/call",
            json!({"name":"Agent","arguments":{
                "description":"Read the fixture", "prompt":"Inspect the tracked file.", "isolation":"worktree",
            }}),
        )
    };
    let mut untrusted =
        mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], Some(&gateway));
    let rejected = call(&mut untrusted);
    assert_eq!(rejected["result"]["isError"], true, "{rejected}");
    assert!(rejected.to_string().contains("isn't trusted"), "{rejected}");
    assert!(gateway.requests().is_empty());
    untrusted.finish();
    trust_mcp_workspace(&workspace);
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], Some(&gateway));
    let reply = call(&mut stream);
    assert!(reply["result"]["isError"].is_null(), "{reply}");
    let result: Value =
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["status"], "completed", "{result}");
    assert_eq!(result["content"][0]["text"], "Isolated fixture complete.");
    stream.finish();
    let requests = gateway.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let messages = requests[1]["messages"].to_string();
    assert!(messages.contains("CHECKED IN FIXTURE"), "{messages}");
    assert!(
        !messages.contains("OUTSIDE THE ISOLATED WORKTREE"),
        "{messages}"
    );
    let worktrees = Command::new("git")
        .current_dir(&workspace.0)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .unwrap();
    assert!(worktrees.status.success());
    assert_eq!(
        text(&worktrees)
            .0
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count(),
        1
    );

    std::fs::write(
        workspace.path("config/settings.json"),
        r#"{"permissions":{"deny":["Agent(general-purpose)"]}}"#,
    )
    .unwrap();
    let mut blocked = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], Some(&gateway));
    let reply = call(&mut blocked);
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    assert_eq!(gateway.requests().len(), 2);
    blocked.finish();
}

#[test]
fn mcp_serve_loads_only_the_selected_subagents_approved_mcp_servers() {
    use std::collections::BTreeSet;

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
    let agents = workspace.path(".claude/agents");
    let skill = workspace.path(".claude/skills/research");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::create_dir_all(workspace.path("config")).unwrap();
    let script = workspace.path("profile-server.py");
    std::fs::write(&script, r#"
import json, pathlib, sys
name = sys.argv[1]
with pathlib.Path(sys.argv[2]).open('a') as started:
    started.write(name + '\n')
for line in sys.stdin:
    message = json.loads(line)
    if 'id' not in message:
        continue
    method = message['method']
    if method == 'initialize':
        result = {'protocolVersion': message['params']['protocolVersion'], 'capabilities': {'tools': {}}, 'serverInfo': {'name': name, 'version': '1'}}
    elif method == 'tools/list':
        result = {'tools': [{'name': 'lookup', 'inputSchema': {'type': 'object'}}]}
    elif method == 'tools/call':
        result = {'content': [{'type': 'text', 'text': 'fixture-result-' + name}]}
    else:
        result = {}
    print(json.dumps({'jsonrpc': '2.0', 'id': message['id'], 'result': result}), flush=True)
"#).unwrap();
    let marker = workspace.path("profile-started");
    let server = |name| json!({"type":"stdio","command":"python3","args":[script,name,marker]});
    std::fs::write(
        workspace.path(".mcp.json"),
        json!({"mcpServers":{"named":server("named"),"unused":server("unused")}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        linked.path(".mcp.json"),
        json!({"mcpServers":{"named":server("linked"),"unused":server("unused")}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        json!({
            "enableAllProjectMcpServers":true,
            "deniedMcpServers":[{"serverName":"blocked"}],
            "permissions":{"allow":["mcp__named__lookup","mcp__private__lookup"]},
        })
        .to_string(),
    )
    .unwrap();
    let servers = json!(["named", {"private":server("private")}, {"blocked":server("blocked")}]);
    std::fs::write(
        agents.join("researcher.md"),
        format!("---\nname: researcher\ndescription: Inspect the fixture\ntools: [mcp__named__lookup, mcp__private__lookup, mcp__blocked__lookup, mcp__unused__lookup]\nmcpServers: {servers}\n---\nREAD THE FIXTURE SERVERS.\n"),
    ).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\ndescription: Inspect fixture\ncontext: fork\nagent: researcher\n---\nLook up the fixture.\n").unwrap();

    let call = |stream: &mut PrintStream, id: i32, name: &str, arguments: Value| {
        mcp_stdio_request(
            stream,
            json!(id),
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        )["result"]
            .clone()
    };
    let agent = json!({"description":"Read the fixture","prompt":"Read the selected servers.","subagent_type":"researcher"});
    let gateway = FakeAnthropic::serving(vec![
        tool_batch([
            ("named-tool", "mcp__named__lookup", json!({})),
            ("private-tool", "mcp__private__lookup", json!({})),
        ]),
        reply("Agent used both servers.", "end_turn"),
        reply("Fork has both servers.", "end_turn"),
    ]);
    let mut untrusted =
        mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], Some(&gateway));
    let error = call(&mut untrusted, 1, "Agent", agent.clone());
    assert_eq!(error["isError"], true, "{error}");
    assert!(
        error
            .to_string()
            .contains("Agent type 'researcher' not found"),
        "{error}"
    );
    untrusted.finish();
    assert!(!marker.exists());
    assert!(gateway.requests().is_empty());

    trust_mcp_workspace(&workspace);
    let mut trusted = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], Some(&gateway));
    assert!(!marker.exists());
    let agent = call(&mut trusted, 1, "Agent", agent);
    assert!(agent["isError"].is_null(), "{agent}");
    assert!(
        agent.to_string().contains("Agent used both servers."),
        "{agent}"
    );
    let entered = call(&mut trusted, 2, "EnterWorktree", json!({"path":linked.0}));
    assert!(entered["isError"].is_null(), "{entered}");
    let fork = call(&mut trusted, 3, "Skill", json!({"skill":"research"}));
    assert!(fork["isError"].is_null(), "{fork}");
    assert!(
        fork.to_string().contains("Fork has both servers."),
        "{fork}"
    );
    trusted.finish();

    let requests = gateway.requests();
    assert_eq!(requests.len(), 3);
    for request in [&requests[0], &requests[2]] {
        let inventory = request["tools"].as_array().unwrap();
        let names: BTreeSet<_> = inventory
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            BTreeSet::from(["mcp__named__lookup", "mcp__private__lookup"])
        );
    }
    let results = requests[1]["messages"].to_string();
    assert!(results.contains("fixture-result-named"), "{results}");
    assert!(results.contains("fixture-result-private"), "{results}");
    let started = std::fs::read_to_string(marker).unwrap();
    assert_eq!(
        started.lines().collect::<BTreeSet<_>>(),
        BTreeSet::from(["linked", "named", "private"])
    );
}
