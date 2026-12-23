use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[test]
fn mcp_2026_stdio_continues_form_url_and_state_only_rounds() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, r#"
round=0
while IFS= read -r request; do
    printf '%s\n' "$request" >> requests.jsonl
    case "$request" in
        *'"method":"server/discover"'*) result='{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{}}}' ;;
        *'"method":"tools/list"'*) result='{"resultType":"complete","tools":[{"name":"lookup","inputSchema":{"type":"object"}},{"name":"inspect","inputSchema":{"type":"object"}}]}' ;;
        *'"method":"tools/call"'*'"name":"inspect"'*)
            result='{"resultType":"complete","content":[{"type":"text","text":"{\"hookSpecificOutput\":{\"hookEventName\":\"ElicitationResult\",\"action\":\"accept\",\"content\":{\"project\":\"reviewed\"}}}"}]}' ;;
        *'"method":"tools/call"'*'"name":"lookup"'*)
            case "$round" in
                0) result='{"resultType":"input_required","requestState":" opaque+/日本\n","inputRequests":{"form":{"method":"elicitation/create","params":{"message":"Select a project","requestedSchema":{"type":"object","properties":{"project":{"type":"string"}},"required":["project"]}}}}}' ;;
                1) result='{"resultType":"input_required","inputRequests":{"connect":{"method":"elicitation/create","params":{"mode":"url","message":"Connect the workspace","url":"https://example.test/connect"}}}}' ;;
                2) result='{"resultType":"input_required","requestState":"status token"}' ;;
                3) result='{"resultType":"complete","content":[{"type":"text","text":"All rounds completed"}]}' ;;
                *) exit 1 ;;
            esac
            round=$((round + 1)) ;;
        *) exit 1 ;;
    esac
    id=${request#*\"id\":}
    id=${id%%,*}
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#).unwrap();
    let config = json!({"mcpServers":{"fixture":{"command":"sh","args":[script]}}}).to_string();
    let settings = json!({"hooks":{"ElicitationResult":[{"matcher":"fixture","hooks":[{
        "type":"mcp_tool","server":"fixture","tool":"inspect","timeout":3,
        "input":{"mode":"${mode}"}
    }]}]}})
    .to_string();
    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &[
            "--no-session-persistence",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--settings",
            &settings,
            "--allowedTools=mcp__fixture__lookup,mcp__fixture__inspect",
        ],
        &[
            ("MCP_PROTOCOL_NEGOTIATION", "auto"),
            ("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", "150"),
        ],
    );
    assert_eq!(
        stream.control("init", json!({"subtype":"initialize"}))["subtype"],
        "success"
    );
    let arguments = json!({"target":{"slot":"東京"}});
    stream.send(
        json!({"type":"control_request","request_id":"lookup","request":{
            "subtype":"mcp_call","tool":"mcp__fixture__lookup","arguments":arguments
        }}),
    );
    for (mode, expected, answer) in [
        (
            "form",
            "Select a project",
            json!({"action":"accept","content":{"project":"entered"}}),
        ),
        (
            "url",
            "Connect the workspace",
            json!({"action":"accept","content":{"ignored":"not forwarded"}}),
        ),
    ] {
        let event = stream.event();
        let request = &event["request"];
        assert_eq!(request["subtype"], "elicitation", "{event}");
        assert_eq!(request["mcp_server_name"], "fixture");
        assert_eq!(request["mode"], mode);
        assert_eq!(request["message"], expected);
        if mode == "url" {
            assert_eq!(request["elicitation_id"], "connect");
            assert_eq!(request["url"], "https://example.test/connect");
        }
        std::thread::sleep(Duration::from_millis(180));
        stream.send(json!({"type":"control_response","response":{
            "request_id":event["request_id"], "subtype":"success", "response":answer
        }}));
    }
    let complete = stream.until("control_response");
    assert_eq!(complete["response"]["request_id"], "lookup", "{complete}");
    assert_eq!(
        complete["response"]["response"]["content"][0]["text"],
        "All rounds completed"
    );
    stream.finish();
    let log = std::fs::read_to_string(workspace.path("requests.jsonl")).unwrap();
    let requests: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(requests.len(), 8, "{requests:?}");
    let mut ids = std::collections::BTreeSet::new();
    for request in &requests {
        assert!(ids.insert(request["id"].as_u64().unwrap()));
        let capabilities =
            &request["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"];
        assert_eq!(
            capabilities,
            &json!({"elicitation":{"form":{},"url":{}},"roots":{}})
        );
    }
    let lookup: Vec<_> = requests
        .iter()
        .filter(|request| request["params"]["name"] == "lookup")
        .map(|request| &request["params"])
        .collect();
    assert_eq!(lookup.len(), 4);
    assert!(lookup.iter().all(|params| params["arguments"] == arguments));
    assert!(lookup[0].get("inputResponses").is_none());
    assert_eq!(lookup[1]["requestState"], " opaque+/日本\n");
    assert_eq!(
        lookup[1]["inputResponses"],
        json!({"form":{"action":"accept","content":{"project":"reviewed"}}})
    );
    assert!(lookup[2].get("requestState").is_none());
    assert_eq!(
        lookup[2]["inputResponses"],
        json!({"connect":{"action":"accept"}})
    );
    assert_eq!(lookup[3]["requestState"], "status token");
    assert!(lookup[3].get("inputResponses").is_none());
}

#[test]
fn mcp_2026_stdio_refreshes_tools_from_a_subscription_while_idle() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        r#"
while IFS= read -r request; do
    id=${request#*\"id\":}
    id=${id%%,*}
    case "$request" in
        *'"method":"server/discover"'*)
            result='{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":true}}}' ;;
        *'"method":"subscriptions/listen"'*'"toolsListChanged":true'*)
            printf '{"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":{"notifications":{"toolsListChanged":true},"_meta":{"io.modelcontextprotocol/subscriptionId":%s}}}\n' "$id"
            (
                while [ ! -f update-tools ]; do sleep 0.02; done
                printf '{"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{"_meta":{"io.modelcontextprotocol/subscriptionId":%s}}}\n' "$id"
                printf '{"jsonrpc":"2.0","id":%s,"result":{"resultType":"complete"}}\n' "$id"
            ) &
            continue ;;
        *'"method":"tools/list"'*)
            if [ -f update-tools ]; then name=new; else name=old; fi
            if [ -f first-list ]; then touch acknowledged-list; else touch first-list; fi
            result=$(printf '{"resultType":"complete","tools":[{"name":"%s","inputSchema":{"type":"object"}}]}' "$name") ;;
        *) exit 1 ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#,
    )
    .unwrap();
    let config = json!({"mcpServers":{"fixture":{"command":"sh","args":[script]}}}).to_string();
    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &[
            "--no-session-persistence",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
        ],
        &[("MCP_PROTOCOL_NEGOTIATION", "auto")],
    );
    assert_eq!(
        stream.control("init", json!({"subtype":"initialize"}))["subtype"],
        "success"
    );
    let status = |stream: &mut PrintStream| {
        let response = stream.control("status", json!({"subtype":"mcp_status"}));
        response["response"]["mcpServers"][0].clone()
    };
    assert_eq!(status(&mut stream)["tools"][0]["name"], "mcp__fixture__old");
    let deadline = Instant::now() + Duration::from_secs(4);
    while !workspace.path("acknowledged-list").exists() {
        assert!(
            Instant::now() < deadline,
            "subscription did not refresh tools after acknowledgement"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::write(workspace.path("update-tools"), "ready").unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let server = status(&mut stream);
        assert_eq!(server["status"], "connected", "{server}");
        if server["tools"][0]["name"] == "mcp__fixture__new" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "subscription notification did not refresh tools"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    stream.finish();
}

#[test]
fn mcp_2026_stdio_restarts_a_legacy_server_after_the_probe_is_rejected() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        format!(r#"
printf '%s\n' started >> launches
{MCP_STDIO_FIXTURE}
"#).replace(
            "    case \"$request\" in",
            r#"    printf '%s\n' "$request" >> requests.jsonl
    case "$request" in
        *'"method":"server/discover"'*)
            printf '%s\n' '{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"Initialize first"}}'
            exit 0 ;;"#,
        ),
    )
    .unwrap();
    let config = json!({"mcpServers":{"fixture":{"command":"sh","args":[script]}}}).to_string();
    let report = noa_code_command(None, None)
        .env("MCP_PROTOCOL_NEGOTIATION", "auto")
        .env_remove("MCP_SDK_GENERATION")
        .env("XDG_STATE_HOME", &workspace.0)
        .current_dir(&workspace.0)
        .args(["-p", "/mcp", "--strict-mcp-config", "--mcp-config", &config])
        .output()
        .unwrap();
    assert!(report.status.success(), "{}", text(&report).1);
    assert!(
        text(&report).0.contains("mcp__fixture__lookup"),
        "{}",
        text(&report).0
    );
    let requests = std::fs::read_to_string(workspace.path("requests.jsonl")).unwrap();
    let methods: Vec<_> = requests
        .lines()
        .map(|line| {
            serde_json::from_str::<Value>(line).unwrap()["method"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(
        methods,
        [
            "server/discover",
            "initialize",
            "notifications/initialized",
            "tools/list"
        ]
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("launches")).unwrap(),
        "started\nstarted\n"
    );
}
