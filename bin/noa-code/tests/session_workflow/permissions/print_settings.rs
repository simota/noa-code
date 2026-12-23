use crate::support::cli::noa_code;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn print_rejects_malformed_explicit_settings_without_exposing_json() {
    let workspace = Workspace::new();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--settings",
            "{malformed private value}",
            "/context",
        ],
        "",
    );
    assert!(!output.status.success());
    assert!(
        text(&output)
            .1
            .contains("Invalid JSON provided to --settings")
    );
    assert!(!text(&output).1.contains("malformed private value"));
}

#[test]
fn print_loads_claude_permissions_and_omits_denied_startup_instructions() {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        r#"{"permissions":{"defaultMode":"plan","deny":["Read(CLAUDE.md)"]},"sandbox":{"enabled":true}}"#,
    )
    .unwrap();
    std::fs::write(workspace.path("CLAUDE.md"), "denied startup instructions").unwrap();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--trust-project-instructions",
            "--output-format",
            "stream-json",
            "--verbose",
            "/context all",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let (stdout, _) = text(&output);
    let init: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    assert_eq!(init["permissionMode"], "plan");
    assert!(!stdout.contains("CLAUDE.md"));
}

#[test]
fn print_web_tools_obey_selection_and_fetch_disable_setting_without_a_model_request() {
    let workspace = Workspace::new();
    for (extra, names) in [
        (vec![], json!(["WebSearch", "WebFetch"])),
        (
            vec!["--disallowedTools=WebSearch,WebFetch(domain:blocked.example)"],
            json!(["WebFetch"]),
        ),
        (
            vec![
                "--settings",
                r#"{"env":{"CLAUDE_CODE_DISABLE_WEB_FETCH":"1"}}"#,
            ],
            json!(["WebSearch"]),
        ),
        (
            vec![
                "--settings",
                r#"{"env":{"CLAUDE_CODE_USE_BEDROCK":"1","AWS_REGION":"us-east-1"}}"#,
                "--allowedTools=WebSearch",
            ],
            json!(["WebFetch"]),
        ),
    ] {
        let mut args = vec![
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--provider",
            "anthropic",
            "--tools=WebSearch,WebFetch",
            "--output-format",
            "stream-json",
            "--verbose",
        ];
        args.extend(extra);
        args.push("/context all");
        let output = noa_code(None, &args, "");
        assert!(output.status.success(), "{}", text(&output).1);
        let (stdout, _) = text(&output);
        let init: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
        assert_eq!(init["tools"], names);
    }
}

#[test]
fn print_web_search_and_fetch_return_sources_and_check_permissions_before_network_use() {
    let workspace = Workspace::new();
    let search_call = json!({
        "type":"server_tool_use","id":"srvtoolu_web","name":"web_search","input":{"query":"Rust documentation"}
    });
    let web_reply = |stop, content, search_requests| {
        let body = json!({"stop_reason":stop,"content":content,
            "usage":{"input_tokens":123,"output_tokens":10,"server_tool_use":{"web_search_requests":search_requests}}}).to_string();
        format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "search",
            "WebSearch",
            json!({
                "query":"Rust documentation","allowed_domains":["docs.example"]
            }),
        )]),
        web_reply("pause_turn", json!([search_call]), 2),
        web_reply(
            "end_turn",
            json!([{
                "type":"web_search_tool_result","tool_use_id":"srvtoolu_web","content":[
                    {"type":"web_search_result","url":"https://docs.example/reference","title":"Reference"}
                ]
            }]),
            1,
        ),
        tool_batch([
            (
                "fetch",
                "WebFetch",
                json!({"url":"https://docs.example/reference","prompt":"Where are macros documented?"}),
            ),
            (
                "blocked",
                "WebFetch",
                json!({"url":"https://blocked.example/private","prompt":"Read this."}),
            ),
        ]),
        web_reply(
            "end_turn",
            json!([
                {"type":"web_fetch_tool_result","tool_use_id":"srvtoolu_fetch","content":{
                    "type":"web_fetch_result","url":"https://docs.example/reference",
                    "content":{"type":"document","title":"Reference","source":{"type":"text","data":"A macro description"}}
                }},
                {"type":"text","text":"See Macros in the Reference."}
            ]),
            0,
        ),
        reply(
            "Read https://docs.example/reference for the macro documentation.",
            "end_turn",
        ),
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--output-format=stream-json",
            "--verbose",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--permission-mode=dontAsk",
            "--tools=WebSearch,WebFetch",
            "--allowedTools=WebSearch,WebFetch(domain:docs.example)",
            "--disallowedTools=WebFetch(domain:blocked.example)",
            "Locate the macro documentation.",
        ],
        "",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stdout.contains("https://docs.example/reference"),
        "{stdout}"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 6);
    let result = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["type"] == "result")
        .unwrap();
    let search_model = requests[1]["model"].as_str().unwrap();
    assert_eq!(result["modelUsage"][search_model]["webSearchRequests"], 3);
    assert_eq!(requests[1]["tools"][0]["type"], "web_search_20250305");
    assert_eq!(
        requests[1]["tools"][0]["allowed_domains"],
        json!(["docs.example"])
    );
    assert_eq!(requests[2]["messages"][1]["content"], json!([search_call]));
    assert!(
        requests[3]["messages"]
            .to_string()
            .contains("https://docs.example/reference")
    );
    assert_eq!(requests[4]["tools"][0]["type"], "web_fetch_20250910");
    assert_eq!(
        requests[4]["messages"],
        json!([{"role":"user","content":"https://docs.example/reference"}])
    );
    let results = requests[5]["messages"].as_array().unwrap().last().unwrap();
    assert!(results.to_string().contains("See Macros in the Reference."));
    assert_eq!(results["content"][1]["tool_use_id"], "blocked");
    assert_eq!(results["content"][1]["is_error"], true);
}
