use super::*;

fn thinking_texts(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().cloned().unwrap_or_default())
        .filter(|block| block["type"] == "thinking")
        .map(|block| block["thinking"].as_str().unwrap().to_owned())
        .collect()
}

async fn probe_bodies(client: &AnthropicClient, status: u16) -> (Vec<Value>, bool) {
    let messages = thinking_history();
    let tools = [ToolSpec {
        name: "read".into(),
        description: String::new(),
        input_schema: json!({"type":"object"}),
    }];
    let request = Request {
        system: "",
        tools: &tools,
        messages: &messages,
    };
    let mut sent = Vec::new();
    let result = client
        .post_model_request(&request, "", None, |builder| {
            let built = builder.build().unwrap();
            sent.push(
                serde_json::from_slice::<Value>(built.body().unwrap().as_bytes().unwrap()).unwrap(),
            );
            std::future::ready(Err::<(), _>(ModelError::Http {
                status,
                body: json!({"error":{"type":"invalid_request_error","message":"unrecognized"}})
                    .to_string(),
                retry_after: None,
            }))
        })
        .await;
    (sent, result.is_err())
}

fn thinking_history() -> Vec<Message> {
    let thinking = |text: &str| Block::Opaque {
        provider: noa_code_core::Provider::Anthropic,
        raw: json!({"type":"thinking","thinking":text,"signature":"sig"}),
    };
    vec![
        Message {
            role: Role::User,
            blocks: vec![Block::Text("first".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![thinking("earlier"), Block::Text("done".into())],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::Text("second".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![
                thinking("current"),
                Block::ToolCall {
                    id: "t".into(),
                    name: "read".into(),
                    input: json!({}),
                },
            ],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "t".into(),
                content: "ok".into(),
                parts: Vec::new(),
                is_error: false,
            }],
        },
    ]
}

#[tokio::test]
async fn a_request_that_cannot_be_built_is_not_retried() {
    let client = AnthropicClient::new("bad\nkey".into(), "http://127.0.0.1:9".into());
    let messages = [Message {
        role: Role::User,
        blocks: vec![Block::Text("hi".into())],
    }];
    let error = client
        .send(
            &Request {
                system: "s",
                tools: &[],
                messages: &messages,
            },
            &mut |_| {},
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ModelError::Protocol(_)), "{error}");
    assert!(!error.is_transient());
}

#[test]
fn only_oversized_requests_are_context_overflows() {
    let too_long = json!({"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 1200000 tokens > 1000000 maximum"}}).to_string();
    assert_eq!(
        context_overflow(400, &too_long).as_deref(),
        Some("HTTP 400: prompt is too long: 1200000 tokens > 1000000 maximum")
    );
    let too_large = json!({"type":"error","error":{"type":"request_too_large","message":"Request exceeds the maximum allowed number of bytes."}}).to_string();
    assert!(
        context_overflow(413, &too_large)
            .unwrap()
            .starts_with("HTTP 413: Request exceeds")
    );
    assert_eq!(context_overflow(413, "").as_deref(), Some("HTTP 413: "));
    let with_output = json!({"type":"error","error":{"type":"invalid_request_error","message":"input length and `max_tokens` exceed context limit: 990000 + 64000 > 1000000, decrease input length or `max_tokens` and try again"}}).to_string();
    assert!(context_overflow(400, &with_output).is_some());
    let invalid = json!({"type":"error","error":{"type":"invalid_request_error","message":"messages: roles must alternate"}}).to_string();
    assert_eq!(context_overflow(400, &invalid), None);
    assert_eq!(context_overflow(529, &too_long), None);
}

#[tokio::test]
async fn unrecognized_gateway_rejections_retry_unchanged_then_without_earlier_thinking() {
    let gateway = featured("https://gateway.example.test", &[]);
    let (sent, failed) = probe_bodies(&gateway, 422).await;
    assert!(failed);
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0], sent[1]);
    assert_eq!(thinking_texts(&sent[0]), ["earlier", "current"]);
    assert_eq!(thinking_texts(&sent[2]), ["current"]);
    assert_eq!(
        sent[2]["messages"][1]["content"],
        json!([{"type":"text","text":"done"}])
    );

    let (direct, _) = probe_bodies(&featured(DEFAULT_BASE_URL, &[]), 400).await;
    assert_eq!(direct.len(), 1);
    let disabled = featured(
        "https://gateway.example.test",
        &[(DISABLE_REPLAYED_THINKING_PROBE, "1")],
    );
    let (off, _) = probe_bodies(&disabled, 400).await;
    assert_eq!(off.len(), 1);
    let mut plain = 0;
    let _ = featured("https://gateway.example.test", &[])
        .post_model_request(&empty_request(), "", None, |_| {
            plain += 1;
            std::future::ready(Err::<(), _>(ModelError::Http {
                status: 400,
                body: "bad".into(),
                retry_after: None,
            }))
        })
        .await;
    assert_eq!(plain, 1);
}
