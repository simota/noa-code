use std::path::Path;
use std::sync::Arc;

use noa_code_agent::{Agent, InstructionSources};
use noa_code_core::{
    Block, Message, ModelClient, ModelError, Request, Response, Role, StopReason, Tool,
    ToolContext, async_trait,
};
use noa_code_tools::{PermissionMode, PermissionRules};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::mcp::{Catalog, Connections, ExplicitServers, ServerSettings};
use crate::tool_selection::Selection;

use super::*;

const STDIO: &str = r#"
while IFS= read -r request; do
    case "$request" in
        *'"method":"initialize"'*) result='{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"Fixture","version":"1"}}' ;;
        *'"method":"tools/list"'*) result='{"tools":[{"name":"lookup","description":"Lookup records","inputSchema":{"type":"object"},"_meta":{"anthropic/alwaysLoad":false}},{"name":"index","inputSchema":{"type":"object"},"_meta":{"anthropic/alwaysLoad":true}},{"name":"restricted","inputSchema":{"type":"object"}}]}' ;;
        *'"method":"tools/call"'*) result='{"content":[{"type":"text","text":"called from fixture"}]}' ;;
        *) continue ;;
    esac
    id=${request#*\"id\":}
    id=${id%%,*}
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

async fn connection(cwd: &Path, always_load: Option<bool>) -> Connections {
    let script = cwd.join("server.sh");
    std::fs::write(&script, STDIO).unwrap();
    let mut cfg = json!({"mcpServers":{"fixture":{"command":"sh","args":[script]}}});
    if let Some(always_load) = always_load {
        cfg["mcpServers"]["fixture"]["alwaysLoad"] = json!(always_load);
    }
    let mut rules = PermissionRules::default();
    let permissions = json!({"permissions":{"deny":["mcp__fixture__restricted"]}});
    rules
        .add_settings(cwd, cwd, false, permissions.as_object().unwrap())
        .unwrap();
    let rules = Arc::new(rules);
    Catalog::load(
        cwd,
        None,
        InstructionSources::default(),
        &rules,
        ExplicitServers::read(&[cfg.to_string().into()], false).unwrap(),
        true,
    )
    .unwrap()
    .connect(
        cwd,
        &rules,
        PermissionMode::Full,
        &Selection::defaults(),
        &ServerSettings::default(),
        (|_| true, |_| true),
    )
    .await
}

fn names(tools: &[Box<dyn Tool>]) -> Vec<String> {
    tools.iter().map(|tool| tool.spec().name).collect()
}

#[tokio::test]
async fn tool_search_loads_only_permitted_tools_and_restores_discovery_from_history() {
    let dir = noa_code_tools::tempdir().unwrap();
    let connections = connection(dir.path(), None).await;
    let mut session = Session::default();
    session.prepare(Mode::Deferred, &[]);
    let tools = session.request_tools(&connections);
    assert_eq!(names(&tools), ["ToolSearch", "mcp__fixture__index"]);
    let cx = ToolContext {
        cwd: dir.path().to_owned(),
    };
    let input = json!({"query":"select:mcp__fixture__restricted,mcp__fixture__lookup"});
    let result = tools[0].run(input.clone(), &cx).await;
    assert!(!result.is_error);
    let body: Value = serde_json::from_str(&result.content).unwrap();
    assert_eq!(body["matches"], json!(["mcp__fixture__lookup"]));
    let history = [
        Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "load".into(),
                name: NAME.into(),
                input,
            }],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "load".into(),
                content: result.content,
                parts: Vec::new(),
                is_error: false,
            }],
        },
    ];
    let mut resumed = Session::default();
    resumed.prepare(Mode::Deferred, &history);
    let loaded = resumed.request_tools(&connections);
    assert_eq!(
        names(&loaded),
        ["ToolSearch", "mcp__fixture__index", "mcp__fixture__lookup"]
    );
    assert_eq!(
        loaded[2].run(json!({}), &cx).await.content,
        "called from fixture"
    );
    resumed.prepare(Mode::Deferred, &[]);
    assert_eq!(
        names(&resumed.request_tools(&connections)),
        ["ToolSearch", "mcp__fixture__index"]
    );
}

#[tokio::test]
async fn explicit_server_deferral_overrides_tool_hints_and_disabled_search_is_eager() {
    let dir = noa_code_tools::tempdir().unwrap();
    let connections = connection(dir.path(), Some(false)).await;
    let mut session = Session::default();
    session.prepare(Mode::Deferred, &[]);
    assert_eq!(names(&session.request_tools(&connections)), ["ToolSearch"]);
    session.prepare(
        Mode::from_config("claude-sonnet-4-6", Some("false"), false, 200_000),
        &[],
    );
    assert_eq!(
        names(&session.request_tools(&connections)),
        ["mcp__fixture__index", "mcp__fixture__lookup"]
    );
}

#[tokio::test]
async fn tool_search_waits_for_a_pending_mcp_server() {
    let dir = noa_code_tools::tempdir().unwrap();
    let cwd = dir.path();
    let connections = Catalog::default()
        .connect(
            cwd,
            &Arc::default(),
            PermissionMode::Full,
            &Selection::defaults(),
            &ServerSettings::default(),
            (|_| true, |_| true),
        )
        .await;
    let script = cwd.join("server.sh");
    std::fs::write(&script, STDIO).unwrap();
    let changes = connections
        .begin_set_servers(&json!({"servers":{"fixture":{"command":"sh","args":[script]}}}))
        .unwrap();
    let mut session = Session::default();
    session.prepare(Mode::Deferred, &[]);
    let tools = session.request_tools(&connections);
    assert_eq!(names(&tools), ["ToolSearch"]);
    let cx = ToolContext {
        cwd: cwd.to_owned(),
    };
    let query = json!({"query":"+fixture lookup", "max_results":1});
    let (result, changes) = tokio::join!(tools[0].run(query, &cx), changes.finish());
    assert_eq!(changes["errors"], json!({}));
    let data: Value = serde_json::from_str(&result.content).unwrap();
    assert_eq!(data["matches"], json!(["mcp__fixture__lookup"]));
}

#[tokio::test]
async fn eager_session_waits_for_selected_connections_and_loads_their_tools() {
    let dir = noa_code_tools::tempdir().unwrap();
    let cwd = dir.path();
    let mut rules = PermissionRules::default();
    let permissions = json!({"permissions":{"deny":["mcp__denied"]}});
    rules
        .add_settings(cwd, cwd, false, permissions.as_object().unwrap())
        .unwrap();
    let connections = Catalog::default()
        .connect(
            cwd,
            &Arc::new(rules),
            PermissionMode::Full,
            &Selection::defaults(),
            &ServerSettings::default(),
            (|_| true, |_| true),
        )
        .await;
    let script = cwd.join("server.sh");
    std::fs::write(&script, STDIO).unwrap();
    let changes = connections
        .begin_set_servers(&json!({"servers":{
            "denied":{"command":"sh","args":[script]},
            "fixture":{"command":"sh","args":[script]},
            "unrelated":{"command":"sh","args":[script]}
        }}))
        .unwrap();
    let fixture = changes
        .attempts
        .into_iter()
        .find(|attempt| attempt.name == "fixture")
        .unwrap();
    let session = Session::default();
    let tools = session.request_tools(&connections);
    assert_eq!(names(&tools), ["WaitForMcpServers"]);
    assert!(!tools[0].spec().description.contains("denied"));
    let cx = ToolContext { cwd: cwd.into() };
    assert!(tools[0].run(json!({"server_names":[]}), &cx).await.is_error);
    let input = json!({"server_names":["fixture","missing","denied"]});
    let (report, connected) = tokio::join!(tools[0].run(input, &cx), fixture.finish());
    connected.unwrap();
    let report: Value = serde_json::from_str(&report.content).unwrap();
    assert_eq!(report["servers"]["fixture"]["status"], "connected");
    assert_eq!(report["servers"]["missing"]["status"], "not_found");
    assert_eq!(report["servers"]["denied"]["status"], "not_found");
    assert!(report["servers"].get("unrelated").is_none());
    assert_eq!(
        report["servers"]["fixture"]["tools"][1],
        "mcp__fixture__lookup"
    );

    let updated = session.request_tools(&connections);
    let tool = updated
        .iter()
        .find(|tool| tool.spec().name == "mcp__fixture__lookup")
        .unwrap();
    assert_eq!(
        tool.run(json!({}), &cx).await.content,
        "called from fixture"
    );
}

#[tokio::test]
async fn catalog_start_lists_pending_servers_and_waits_for_always_loaded_tools() {
    let dir = noa_code_tools::tempdir().unwrap();
    let cwd = dir.path();
    let script = cwd.join("server.sh");
    std::fs::write(&script, STDIO).unwrap();
    let config = json!({"mcpServers":{
        "fixture":{"command":"sh","args":[script],"alwaysLoad":true},
        "failed":{"command":cwd.join("missing-executable")}
    }});
    let knobs = json!({"env":{"MCP_CONNECTION_NONBLOCKING":"1","MCP_CONNECT_TIMEOUT_MS":"5000"}});
    let settings = crate::settings::Settings::load(
        cwd,
        None,
        InstructionSources::default(),
        Some(("{}".into(), knobs.as_object().unwrap().clone())),
    )
    .unwrap();
    let (connections, startup) = Catalog::load(
        cwd,
        None,
        InstructionSources::default(),
        &settings.permissions,
        ExplicitServers::read(&[config.to_string().into()], false).unwrap(),
        true,
    )
    .unwrap()
    .start(
        cwd,
        &settings.permissions,
        PermissionMode::Full,
        &Selection::defaults(),
        &ServerSettings::default(),
        (|_| true, |_| true),
    );
    assert_eq!(connections.pending_servers(), ["failed", "fixture"]);
    connections
        .wait_for_startup(&settings, false, false, true)
        .await;
    assert!(names(&connections.model_tools()).contains(&"mcp__fixture__lookup".into()));
    startup.join_all().await;
    assert_eq!(
        connections.metadata().0,
        [
            json!({"name":"failed","status":"failed"}),
            json!({"name":"fixture","status":"connected"}),
        ]
    );
    assert_eq!(
        names(&Session::default().request_tools(&connections)),
        [
            "mcp__fixture__index",
            "mcp__fixture__lookup",
            "mcp__fixture__restricted",
        ]
    );
}

struct RecallModel(Arc<Notify>);

#[async_trait]
impl ModelClient for RecallModel {
    async fn send(
        &self,
        request: &Request<'_>,
        _: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError> {
        let target = "mcp__fixture__lookup";
        let (block, stop) = match &request.messages.last().unwrap().blocks[0] {
            Block::ToolResult { content, .. } => {
                (Block::Text(content.clone()), StopReason::EndTurn)
            }
            _ => {
                assert!(!request.tools.iter().any(|tool| tool.name == target));
                self.0.notify_one();
                (
                    Block::ToolCall {
                        id: "recall".into(),
                        name: target.into(),
                        input: json!({}),
                    },
                    StopReason::ToolUse,
                )
            }
        };
        Ok(Response {
            blocks: vec![block],
            stop,
            cached_input_tokens: None,
        })
    }
}

#[tokio::test]
async fn resume_calls_the_saved_tool_while_its_first_connection_is_pending() {
    let dir = noa_code_tools::tempdir().unwrap();
    let cwd = dir.path();
    let connections = Catalog::default()
        .connect(
            cwd,
            &Arc::default(),
            PermissionMode::Full,
            &Selection::defaults(),
            &ServerSettings::default(),
            (|_| true, |_| true),
        )
        .await;
    let script = cwd.join("server.sh");
    std::fs::write(&script, STDIO).unwrap();
    let changes = connections
        .begin_set_servers(&json!({"servers":{"fixture":{"command":"sh","args":[script]}}}))
        .unwrap();
    let history = vec![
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Look up the previous record.".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "old".into(),
                name: "mcp__fixture__lookup".into(),
                input: json!({}),
            }],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "old".into(),
                content: "previous answer".into(),
                parts: Vec::new(),
                is_error: false,
            }],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("The record was found.".into())],
        },
    ];
    let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
    terminal.mcp = Some(connections);
    terminal.mcp_search.prepare(Mode::Deferred, &history);
    let requested = Arc::new(Notify::new());
    let agent = Agent {
        client: Box::new(RecallModel(requested.clone())),
        fallback: None,
        tools: Vec::new(),
        system: String::new(),
        system_update: Arc::default(),
        file_instructions: None,
        cx: ToolContext { cwd: cwd.into() },
        additional_directories: Vec::new(),
        max_turns: 2,
        retry: crate::runtime::retry(),
    };
    let (outcome, discovery) = tokio::join!(
        agent.run_from(
            Some("Look it up again."),
            history,
            Some(StopReason::EndTurn),
            &mut terminal,
            None
        ),
        async {
            requested.notified().await;
            changes.finish().await
        }
    );
    assert_eq!(discovery["errors"], json!({}));
    let outcome = outcome.unwrap();
    assert_eq!(outcome.stop, StopReason::EndTurn);
    assert_eq!(outcome.final_text, "called from fixture");
}
