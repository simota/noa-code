use crate::support::cli::noa_code;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn sdk_confirms_the_gateway_model_before_switching_and_retries_a_refused_confirmation() {
    let workspace = Workspace::new();
    let response = |status, body: Value| {
        let body = body.to_string();
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    let server = FakeAnthropic::serving(vec![
        response(
            "404 Not Found",
            json!({"type":"error","error":{"type":"not_found_error","message":"model: tenant/deployment"}}),
        ),
        response(
            "200 OK",
            json!({"type":"message","model":"tenant/deployment","content":[],"stop_reason":"max_tokens"}),
        ),
    ]);
    let frames: String = [
        json!({"subtype":"set_model","model":"claude-sonnet-4-6"}),
        json!({"subtype":"get_context_usage","detail":"summary"}),
        json!({"subtype":"set_model","model":"claude-sonnet-4-6"}),
        json!({"subtype":"set_model","model":"claude-sonnet-4-6"}),
        json!({"subtype":"get_context_usage","detail":"summary"}),
    ]
    .into_iter()
    .enumerate()
    .map(|(id, request)| {
        format!(
            "{}\n",
            json!({"type":"control_request","request_id": id.to_string(),"request":request})
        )
    })
    .collect();
    let output = noa_code_in_state(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--no-session-persistence",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--model",
            "opus",
            "--settings",
            r#"{"modelOverrides":{"claude-sonnet-4-6":"tenant/deployment"},"env":{"CLAUDE_CODE_EXTRA_BODY":"{\"max_tokens\":999,\"stream\":true}"}}"#,
        ],
        &frames,
        None,
        Some(&workspace.0),
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let frames: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 5, "{stdout}");
    assert_eq!(frames[0]["response"]["error_code"], "model_not_found");
    assert_eq!(
        frames[1]["response"]["response"]["model"],
        "claude-opus-5-5"
    );
    for frame in &frames[2..] {
        assert_eq!(frame["response"]["response"]["model"], "claude-sonnet-4-6");
    }
    assert_eq!(
        server.requests(),
        vec![
            json!({
                "model":"tenant/deployment","max_tokens":1,"messages":[{"role":"user","content":"hi"}]
            });
            2
        ]
    );
}

#[test]
fn sdk_model_confirmation_rejects_unusable_direct_ids_locally() {
    let workspace = Workspace::new();
    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &["--no-session-persistence", "--model", "opus"],
        &[
            ("ANTHROPIC_BASE_URL", "https://api.anthropic.com"),
            ("HTTPS_PROXY", "http://127.0.0.1:9"),
            ("NO_PROXY", ""),
        ],
    );
    for (id, name, expected) in [
        (
            "empty",
            " ",
            "Model \"(unrecognized model name)\" is not a recognized model id. Run /model to see available models.",
        ),
        (
            "display",
            "Sonnet 5",
            "Model \"Sonnet5\" is not a recognized model id. Did you mean 'claude-sonnet-5'?",
        ),
    ] {
        let response = stream.control(id, json!({"subtype":"set_model","model":name}));
        assert_eq!(response["error_code"], "catalog_unknown", "{response}");
        assert_eq!(response["error"], expected);
        assert_eq!(response["model"], "claude-opus-5-5");
    }
    let response = stream.control("alias", json!({"subtype":"set_model","model":" SONNET "}));
    assert_eq!(response["response"]["model"], "claude-sonnet-5-5");
    let response = stream.control("default", json!({"subtype":"set_model","model":"DEFAUlt"}));
    assert_eq!(response["response"]["model"], "claude-opus-5-5");
    stream.finish();
}

#[test]
fn sdk_thinking_controls_respond_before_opening_the_model() {
    let frames = [
        json!({}),
        json!({"max_thinking_tokens":0}),
        json!({"max_thinking_tokens":4096.0,"thinking_display":"summarized"}),
        json!({"thinking_display":"highlights"}),
        json!({"max_thinking_tokens":-1}),
        json!({"max_thinking_tokens":4.5}),
        json!({"max_thinking_tokens":"4096"}),
        json!({"max_thinking_tokens":0,"thinking_display":"updates"}),
        json!({"max_thinking_tokens":null,"thinking_display":null}),
    ]
    .into_iter()
    .enumerate()
    .map(|(id, mut request)| {
        request["subtype"] = json!("set_max_thinking_tokens");
        format!(
            "{}\n",
            json!({"type":"control_request","request_id":id.to_string(),"request":request})
        )
    })
    .collect::<String>();
    let output = noa_code(
        None,
        &[
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--thinking",
            "enabled",
            "--max-thinking-tokens",
            "4096",
            "--thinking-display",
            "omitted",
        ],
        &frames,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let responses = text(&output)
        .0
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), 9);
    for (id, frame) in responses.iter().enumerate() {
        assert_eq!(frame["type"], "control_response");
        let response = &frame["response"];
        assert_eq!(response["request_id"], id.to_string());
        if (5..=7).contains(&id) {
            assert_eq!(response["subtype"], "error");
            assert_eq!(
                response["error"],
                "set_max_thinking_tokens: max_thinking_tokens must be an integer or null and thinking_display must be \"summarized\", \"omitted\", \"highlights\", or null",
            );
        } else {
            assert_eq!(
                *response,
                json!({"subtype":"success","request_id":id.to_string()})
            );
        }
    }
}
