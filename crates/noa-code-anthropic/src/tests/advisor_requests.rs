use super::*;

#[test]
fn advisor_history_keeps_the_wire_beta_after_disabling_the_tool() {
    let call =
        json!({"type":"server_tool_use","name":"advisor","id":"srvtoolu_advisor","input":{}});
    let reply = json!({
        "type":"advisor_tool_result","tool_use_id":"srvtoolu_advisor",
        "content":{"type":"advisor_tool_result_error","error_code":"overloaded"}
    });
    let messages = [
        Message {
            role: Role::Assistant,
            blocks: [
                json!({"type":"thinking","thinking":"fixture","signature":"sig"}),
                call.clone(),
                reply.clone(),
            ]
            .into_iter()
            .map(|raw| Block::Opaque {
                provider: noa_code_core::Provider::Anthropic,
                raw,
            })
            .collect(),
        },
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Follow up".into())],
        },
    ];
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into());
    let request = Request {
        system: "",
        tools: &[],
        messages: &messages,
    };
    let sent = client
        .model_request(&request, "", None, false, &RequestOverrides::default())
        .0
        .build()
        .unwrap();
    let headers = sent.headers()["anthropic-beta"].to_str().unwrap();
    assert!(headers.split(',').any(|beta| beta == advisor::BETA));
    assert!(
        headers
            .split(',')
            .any(|beta| beta == advisor::THINKING_BINDING_BETA)
    );
    let body: Value = serde_json::from_slice(sent.body().unwrap().as_bytes().unwrap()).unwrap();
    assert_eq!(body["tools"], json!([]));
    assert_eq!(body["messages"][0]["content"][1], call);
    assert_eq!(body["messages"][0]["content"][2], reply);
    assert_eq!(
        body["thinking"]["block_binding"]["prefix_mismatch_behavior"],
        "drop_block"
    );
}

#[test]
fn advisor_thinking_binding_beta_tracks_changes_after_native_compaction() {
    let anthropic_block = |raw| Block::Opaque {
        provider: noa_code_core::Provider::Anthropic,
        raw,
    };
    let thought = |model: &str| Message {
        role: Role::Assistant,
        blocks: vec![
            anthropic_block(json!({"type":"redacted_thinking","data":"fixture"})),
            Block::AdvisorThinkingBinding(AdvisorThinkingBinding {
                model: Some(model.into()),
                drop_mismatched: false,
            }),
        ],
    };
    let messages = [
        thought("claude-opus-4-8"),
        Message {
            role: Role::Assistant,
            blocks: vec![anthropic_block(
                json!({"type":"compaction","content":"Review summarized."}),
            )],
        },
        thought("claude-opus-5-5"),
    ];
    let mut client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into());
    client.advisor_model = Some("claude-opus-5-5".into());
    let sends_binding = |client: &AnthropicClient, messages| {
        let request = Request {
            system: "",
            tools: &[],
            messages,
        };
        let sent = client
            .model_request(&request, "", None, false, &RequestOverrides::default())
            .0
            .build()
            .unwrap();
        sent.headers()["anthropic-beta"]
            .to_str()
            .unwrap()
            .split(',')
            .any(|beta| beta == advisor::THINKING_BINDING_BETA)
    };
    assert!(sends_binding(&client, &messages[..1]));
    assert!(!sends_binding(&client, &messages[..2]));
    client.advisor_model = None;
    assert!(sends_binding(&client, &messages));
}
