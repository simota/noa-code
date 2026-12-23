use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn mcp_read_only_calls_on_one_server_complete_in_reverse_wire_order() {
    let workspace = Workspace::new();
    let script = workspace.path("parallel.py");
    std::fs::write(
        &script,
        r#"
import json
import sys

def send(request, result):
    print(json.dumps({"jsonrpc":"2.0","id":request["id"],"result":result}),flush=True)

pending = []
phase = 0
for line in sys.stdin:
    request = json.loads(line)
    if request["method"] == "initialize":
        send(request, {"protocolVersion":"2024-11-05","capabilities":{"tools":{}},
                       "serverInfo":{"name":"parallel","version":"1"}})
    elif request["method"] == "tools/list":
        send(request, {"tools":[
            {"name":"lookup","annotations":{"readOnlyHint":True},"inputSchema":{"type":"object"}},
            {"name":"update","annotations":{"idempotentHint":True},"inputSchema":{"type":"object"}}
        ]})
    elif request["method"] == "tools/call":
        key = request["params"]["arguments"]["key"]
        if request["params"]["name"] == "update":
            assert (key, phase) in [("before", 0), ("after", 2)]
            phase += 1
            send(request, {"content":[{"type":"text","text":key}]})
            continue
        assert phase == 1
        pending.append(request)
        if len(pending) == 2:
            assert pending[0]["id"] != pending[1]["id"]
            for call in reversed(pending):
                send(call, {"content":[{"type":"text","text":call["params"]["arguments"]["key"]}]})
            phase = 2
"#,
    )
    .unwrap();
    let config = json!({"mcpServers":{"fixture":{"command":"python3","args":[script]}}});
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            ("before", "mcp__fixture__update", json!({"key":"before"})),
            ("first", "mcp__fixture__lookup", json!({"key":"alpha"})),
            ("second", "mcp__fixture__lookup", json!({"key":"beta"})),
            ("after", "mcp__fixture__update", json!({"key":"after"})),
        ]),
        reply("Lookups completed.", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("MCP_CONNECTION_NONBLOCKING", "0")
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy")
        .env("MCP_TOOL_TIMEOUT", "1500")
        .args([
            "--strict-mcp-config",
            "--mcp-config",
            &config.to_string(),
            "--allowedTools=mcp__fixture__*",
            "-p",
            "Look up alpha and beta.",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = server.requests();
    let results = requests[1]["messages"][2]["content"].as_array().unwrap();
    assert_eq!(results.len(), 4);
    for (result, (id, content)) in results.iter().zip([
        ("before", "before"),
        ("first", "alpha"),
        ("second", "beta"),
        ("after", "after"),
    ]) {
        assert_eq!(result["tool_use_id"], id);
        assert_eq!(result["content"], content);
    }
}

#[test]
fn mcp_model_uses_flattened_schemas_and_keeps_other_tools_when_one_is_invalid() {
    let workspace = Workspace::new();
    let script = workspace.path("schemas.py");
    std::fs::write(
        &script,
        r##"
import json
import sys

branches = [{"properties":{"by_id":{"type":"string"}},"required":["by_id"]},
            {"properties":{"by_name":{"type":"string"}},"required":["by_name"]}]
schemas = {
    "either":{"$defs":{"id":branches[0],"name":branches[1]},
              "oneOf":[{"$ref":"#/$defs/id"},{"$ref":"#/$defs/name"}]},
    "both":{"type":"object","allOf":branches},
    "valid":{"type":"object","properties":{"nested":{"type":"object","properties":{"two words":{"type":"string"}}}}},
    "missing_ref":{"oneOf":[{"$ref":"#/$defs/missing"}]},
    "malformed":{"type":"object","properties":{"flag":{"type":"nonsense"}}},
    "bad_name":{"type":"object","properties":{"two words":{"type":"string"}}},
    "private_invalid":{"type":"object","required":False},
}
for frame in sys.stdin:
    request = json.loads(frame)
    method = request["method"]
    if method == "initialize":
        result = {"protocolVersion":"2024-11-05","capabilities":{"tools":{}},
                  "serverInfo":{"name":"schema fixture","version":"1"}}
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        result = {"tools":[{"name":n,"description":"Fixture "+n,"inputSchema":s} for n,s in schemas.items()]
            + [{"name":"duplicate","inputSchema":{"type":"object"}}] * 2
            + [{"name":"app_invalid","inputSchema":{"type":"array"},"_meta":{"ui":{"visibility":["app"]}}}]}
    elif method == "tools/call":
        args = request["params"]["arguments"]
        result = {"content":[{"type":"text","text":json.dumps(args, sort_keys=True)}]}
    else:
        raise RuntimeError(method)
    print(json.dumps({"jsonrpc":"2.0","id":request["id"],"result":result}),flush=True)
"##,
    )
    .unwrap();
    let config =
        json!({"mcpServers":{"fixture":{"command":"python3","args":[script]}}}).to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            ("union", "mcp__fixture__either", json!({"by_id":"42"})),
            (
                "all",
                "mcp__fixture__both",
                json!({"by_id":"42","by_name":"demo"}),
            ),
            (
                "valid",
                "mcp__fixture__valid",
                json!({"nested":{"two words":"ok"}}),
            ),
        ]),
        reply("Used the remaining tools.", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("MCP_CONNECTION_NONBLOCKING", "0")
        .env("MCP_PROTOCOL_NEGOTIATION", "legacy")
        .args([
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--allowedTools=mcp__fixture__*",
            "--disallowedTools=mcp__fixture__private_invalid",
            "-p",
            "Use the MCP tools.",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = server.requests();
    let tools: Vec<_> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|tool| tool["name"].as_str().unwrap().starts_with("mcp__fixture__"))
        .collect();
    assert_eq!(tools.len(), 3, "{tools:?}\n{}", text(&output).1);
    let tool = |name: &str| {
        *tools
            .iter()
            .find(|tool| tool["name"] == format!("mcp__fixture__{name}"))
            .unwrap()
    };
    let either = tool("either");
    let properties = json!({"by_id":{"type":"string"},"by_name":{"type":"string"}});
    assert_eq!(either["input_schema"]["properties"], properties);
    assert_eq!(either["input_schema"]["type"], "object");
    assert!(either["input_schema"].get("oneOf").is_none());
    assert!(
        either["description"]
            .as_str()
            .unwrap()
            .starts_with("Use exactly one of these parameter groups")
    );
    assert_eq!(
        tool("both")["input_schema"],
        json!({"type":"object","properties":properties,"required":["by_id","by_name"]})
    );
    let notes = requests[0]["messages"].to_string();
    assert!(notes.contains("mcp__fixture__malformed") && notes.contains("mcp__fixture__bad_name"));
    assert!(
        notes.contains("mcp__fixture__missing_ref") && notes.contains("unresolved local reference")
    );
    assert!(
        notes.contains("mcp__fixture__duplicate")
            && !notes.contains("mcp__fixture__private_invalid")
    );
    assert!(!notes.contains("mcp__fixture__app_invalid"));
    let results = requests[1]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_array()
        .unwrap();
    assert_eq!(results.len(), 3);
    let result = |id: &str| {
        results
            .iter()
            .find(|item| item["tool_use_id"] == id)
            .unwrap()
    };
    assert_eq!(result("union")["content"], r#"{"by_id": "42"}"#);
    assert_eq!(
        result("all")["content"],
        r#"{"by_id": "42", "by_name": "demo"}"#
    );
    assert_eq!(
        result("valid")["content"],
        r#"{"nested": {"two words": "ok"}}"#
    );
}

#[test]
fn mcp_2026_stdio_discovers_and_invokes_tools_without_legacy_initialization() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        r#"
while IFS= read -r request; do
    printf '%s\n' "$request" >> requests.jsonl
    case "$request" in
        *'"method":"server/discover"'*)
            result='{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{}},"_meta":{"io.modelcontextprotocol/serverInfo":{"name":"Modern fixture","version":"1"}}}' ;;
        *'"method":"tools/list"'*) result='{"resultType":"complete","tools":[{"name":"lookup","inputSchema":{"type":"object"}}]}' ;;
        *'"method":"tools/call"'*) result='{"resultType":"complete","content":[{"type":"text","text":"Modern MCP result"}]}' ;;
        *) exit 1 ;;
    esac
    id=${request#*\"id\":}
    id=${id%%,*}
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#,
    )
    .unwrap();
    let config = json!({"mcpServers":{"fixture":{"command":"sh","args":[script]}}}).to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("lookup", "mcp__fixture__lookup", json!({}))]),
        reply("Finished.", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .env("MCP_PROTOCOL_NEGOTIATION", "auto")
        .env_remove("MCP_SDK_GENERATION")
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("XDG_STATE_HOME", &workspace.0)
        .current_dir(&workspace.0)
        .args([
            "-p",
            "Look up a record",
            "--allowedTools",
            "mcp__fixture__*",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(
        server.requests()[1]["messages"][2]["content"][0]["content"],
        "Modern MCP result"
    );
    let requests = std::fs::read_to_string(workspace.path("requests.jsonl")).unwrap();
    let methods: Vec<_> = requests
        .lines()
        .map(|line| {
            let request: Value = serde_json::from_str(line).unwrap();
            let meta = &request["params"]["_meta"];
            assert_eq!(
                meta["io.modelcontextprotocol/protocolVersion"],
                "2026-07-28"
            );
            assert_eq!(
                meta["io.modelcontextprotocol/clientInfo"]["name"],
                "noa-code"
            );
            assert_eq!(
                meta["io.modelcontextprotocol/clientCapabilities"],
                json!({"roots":{}})
            );
            request["method"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(methods, ["server/discover", "tools/list", "tools/call"]);
}

#[test]
fn mcp_stdio_reports_granted_roots_in_legacy_and_multi_round_requests() {
    for modern in [false, true] {
        let workspace = Workspace::new();
        let extra = workspace.path("a directory #日本");
        let settings_root = workspace.path("settings directory");
        for directory in [&extra, &settings_root, &workspace.path("other directory")] {
            std::fs::create_dir(directory).unwrap();
        }
        let script = workspace.path("roots.sh");
        std::fs::write(
            &script,
            r#"
while IFS= read -r request; do
    id=${request#*\"id\":}
    id=${id%%,*}
    case "$request" in
        *'"method":"initialize"'*)
            printf '%s\n' "$request" > capability.json
            result='{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}' ;;
        *'"method":"server/discover"'*)
            printf '%s\n' "$request" > capability.json
            result='{"supportedVersions":["2026-07-28"],"capabilities":{"tools":{}}}' ;;
        *'"method":"notifications/initialized"'*) continue ;;
        *'"method":"tools/list"'*)
            if [ "$1" = legacy ]; then
                printf '%s\n' '{"jsonrpc":"2.0","id":"roots-request","method":"roots/list"}'
                IFS= read -r reply || exit 1
                printf '%s\n' "$reply" > roots.json
            fi
            result='{"tools":[{"name":"lookup","inputSchema":{"type":"object"}}]}' ;;
        *'"method":"tools/call"'*'"inputResponses"'*)
            printf '%s\n' "$request" > roots.json
            result='{"content":[{"type":"text","text":"Got workspace roots"}]}' ;;
        *'"method":"tools/call"'*)
            if [ "$1" = modern ]; then
                result='{"resultType":"input_required","inputRequests":{"workspace":{"method":"roots/list"}}}'
            else
                result='{"content":[{"type":"text","text":"Got workspace roots"}]}'
            fi ;;
        *) exit 1 ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#,
        )
        .unwrap();
        let version = if modern { "modern" } else { "legacy" };
        let config =
            json!({"mcpServers":{"fixture":{"command":"sh","args":[script,version]}}}).to_string();
        let settings =
            json!({"permissions":{"additionalDirectories":[settings_root,extra]}}).to_string();
        let mut stream = PrintStream::offline_with_env(
            &workspace,
            &[
                "--no-session-persistence",
                "--strict-mcp-config",
                "--mcp-config",
                &config,
                "--settings",
                &settings,
                "--allowedTools=mcp__fixture__lookup",
                &format!("--add-dir={}", extra.display()),
            ],
            &[(
                "MCP_PROTOCOL_NEGOTIATION",
                if modern { "auto" } else { "legacy" },
            )],
        );
        let result = stream.control("call", json!({"subtype":"mcp_call","tool":"mcp__fixture__lookup","arguments":{"unchanged":true}}));
        assert_eq!(
            result["response"]["content"][0]["text"], "Got workspace roots",
            "{version}: {result}"
        );
        stream.finish();
        let read = |path| {
            serde_json::from_slice::<Value>(&std::fs::read(workspace.path(path)).unwrap()).unwrap()
        };
        let discovery = read("capability.json");
        let reply = read("roots.json");
        let roots = if modern {
            assert_eq!(
                discovery["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"]["roots"],
                json!({})
            );
            assert_eq!(reply["params"]["arguments"], json!({"unchanged":true}));
            &reply["params"]["inputResponses"]["workspace"]["roots"]
        } else {
            assert_eq!(
                discovery["params"]["capabilities"]["roots"],
                json!({"listChanged":true})
            );
            assert_eq!(reply["id"], "roots-request");
            &reply["result"]["roots"]
        };
        let actual: Vec<_> = roots
            .as_array()
            .unwrap()
            .iter()
            .map(|root| root["uri"].as_str().unwrap())
            .collect();
        let expected: Vec<String> = [&workspace.0, &settings_root, &extra]
            .into_iter()
            .map(|path| {
                reqwest::Url::from_file_path(path.canonicalize().unwrap())
                    .unwrap()
                    .into()
            })
            .collect();
        assert_eq!(actual, expected);
        assert!(actual[2].contains("a%20directory%20%23%E6%97%A5%E6%9C%AC"));
    }
}
