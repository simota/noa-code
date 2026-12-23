use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::mcp_fixtures::mcp_stdio_initialized_command;
use crate::support::mcp_fixtures::mcp_stdio_request;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn mcp_serve_searches_exposed_tools_and_returns_validated_findings() {
    let workspace = Workspace::new();
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-11-25", &[], None);
    let list = mcp_stdio_request(&mut stream, json!(1), "tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "ReportFindings"));
    let deferred = tools
        .iter()
        .filter(|tool| tool["shouldDefer"] == true)
        .count();
    assert_eq!(deferred, 11);
    assert!(tools.iter().any(|tool| tool["name"] == "ToolSearch"));
    let mut id = 2;
    let mut call = |name: &str, arguments: Value| {
        let reply = mcp_stdio_request(
            &mut stream,
            json!(id),
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        );
        id += 1;
        reply["result"].clone()
    };
    let result_value = |response: Value| {
        assert!(response["isError"].is_null(), "{response}");
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let query = "SELECT:Read,WebFetch,Missing,KillBash,TaskStop,webfetch,CronList";
    let exact = result_value(call("ToolSearch", json!({"query":query,"max_results":1})));
    assert_eq!(
        exact,
        json!({
            "query":query,"matches":["Read","WebFetch","TaskStop","CronList"],"total_deferred_tools":deferred,
        })
    );
    let keywords = result_value(call(
        "ToolSearch",
        json!({"query":"+web search","max_results":1.5}),
    ));
    assert_eq!(keywords["matches"], json!(["WebSearch"]));
    for query in ["+Read", "unknown-fixture-tool", "", "select:"] {
        let empty = result_value(call("ToolSearch", json!({"query":query})));
        assert_eq!(empty["matches"], json!([]), "{empty}");
    }
    let invalid = call("ToolSearch", json!({"query":"search","max_results":"1"}));
    assert_eq!(invalid["isError"], true, "{invalid}");

    let finding = json!({
        "file":"src/main.rs","line":3,"summary":"A review finding",
        "failure_scenario":"An empty fixture record returns the wrong total.",
        "category":"correctness","severity":"important","verdict":"CONFIRMED",
        "short_summary":"Wrong total","outcome":"fixed",
    });
    let mut annotated = finding.clone();
    annotated["extra"] = json!("not part of a finding");
    let reported = result_value(call(
        "ReportFindings",
        json!({"level":"high","findings":[annotated]}),
    ));
    assert_eq!(
        reported,
        json!({"count":1,"level":"high","findings":[finding]})
    );
    let empty = result_value(call("ReportFindings", json!({"findings":[]})));
    assert_eq!(empty, json!({"count":0,"findings":[]}));
    for arguments in [
        json!({"findings":[{"file":"src/main.rs","summary":"Missing scenario"}]}),
        json!({"findings":[],"level":"invalid"}),
        json!({"findings":[],"unexpected":true}),
        json!({"findings":vec![finding; 33]}),
    ] {
        let error = call("ReportFindings", arguments);
        assert_eq!(error["isError"], true, "{error}");
    }
    stream.finish();
}

#[test]
fn mcp_serve_tool_search_respects_permissions_and_the_disable_setting() {
    for disabled in [
        None,
        Some(("ENABLE_TOOL_SEARCH", "false")),
        Some(("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS", "1")),
    ] {
        let workspace = Workspace::new();
        std::fs::create_dir(workspace.path("config")).unwrap();
        let mut settings = json!({"permissions":{"deny":["WebSearch","ReportFindings"]}});
        if let Some((variable, value)) = disabled {
            settings["env"][variable] = json!(value);
        }
        std::fs::write(workspace.path("config/settings.json"), settings.to_string()).unwrap();
        let mut stream = mcp_stdio_initialized_command(&workspace, "2025-11-25", &[], None);
        let list = mcp_stdio_request(&mut stream, json!(1), "tools/list", json!({}));
        let tools = list["result"]["tools"].as_array().unwrap();
        for name in ["WebSearch", "ReportFindings"] {
            assert!(!tools.iter().any(|tool| tool["name"] == name), "{list}");
        }
        assert_eq!(
            tools.iter().any(|tool| tool["name"] == "ToolSearch"),
            disabled.is_none()
        );
        let reply = mcp_stdio_request(
            &mut stream,
            json!(2),
            "tools/call",
            json!({
                "name":"ToolSearch","arguments":{"query":"select:WebSearch,ReportFindings,Read"}
            }),
        );
        if disabled.is_some() {
            assert_eq!(reply["error"]["code"], -32602, "{reply}");
        } else {
            let search: Value =
                serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assert_eq!(search["matches"], json!(["Read"]), "{search}");
            assert_eq!(search["total_deferred_tools"], 10, "{search}");
        }
        stream.finish();
    }
}

#[test]
fn mcp_serve_web_tools_use_the_configured_gateway_after_permission_checks() {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path("config")).unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        json!({
            "env":{"CLAUDE_CODE_MAX_WEB_SEARCHES_PER_SESSION":"1","CLAUDE_CODE_WEB_SEARCH_REFILLS_PER_HOUR":"0"},
            "permissions":{"allow":["WebSearch","WebFetch"],"deny":["WebFetch(domain:blocked.example)"]}
        }).to_string(),
    ).unwrap();
    let body = json!({"stop_reason":"end_turn","content":[
        {"type":"web_search_tool_result","tool_use_id":"srvtoolu_fixture","content":[
            {"type":"web_search_result","url":"https://docs.example/fixture","title":"Fixture result"}
        ]}
    ],"usage":{"input_tokens":2,"output_tokens":1,"server_tool_use":{"web_search_requests":1}}})
    .to_string();
    let gateway = FakeAnthropic::serving(vec![format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len(),
    )]);
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-11-25", &[], Some(&gateway));
    let list = mcp_stdio_request(&mut stream, json!(1), "tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let fetch = tools
        .iter()
        .find(|tool| tool["name"] == "WebFetch")
        .unwrap();
    assert_eq!(fetch["inputSchema"]["properties"]["offset"]["minimum"], 0);
    assert!(tools.iter().any(|tool| tool["name"] == "WebSearch"));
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
    for (value, message) in [
        (
            json!({"url":"https://blocked.example/fixture","prompt":"Fixture question"}),
            "denied",
        ),
        (
            json!({"url":"http://localhost","prompt":"Fixture question"}),
            "public domain",
        ),
        (
            json!({"url":"https://docs.example/fixture","prompt":"Fixture question","offset":-1}),
            "nonnegative integer",
        ),
    ] {
        let reply = call("WebFetch", value);
        assert_eq!(reply["isError"], true, "{reply}");
        assert!(
            reply["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(message),
            "{reply}"
        );
    }
    assert!(gateway.requests().is_empty());
    let answer = call(
        "WebSearch",
        json!({"query":"fixture question","allowed_domains":["docs.example"]}),
    );
    let answer: Value =
        serde_json::from_str(answer["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(
        answer.to_string().contains("https://docs.example/fixture"),
        "{answer}"
    );
    let limited = call("WebSearch", json!({"query":"second question"}));
    assert!(
        limited["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("limit was reached"),
        "{limited}"
    );
    stream.finish();
    let requests = gateway.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(
        requests[0]["tools"][0]["allowed_domains"],
        json!(["docs.example"])
    );
}
