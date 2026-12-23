use super::*;

#[test]
fn local_compaction_can_use_a_threshold_below_the_server_minimum() {
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into())
        .with_compaction_trigger(17_000);
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    let body = client.body(&request);
    assert_eq!(
        body["context_management"]["edits"][0]["trigger"]["value"],
        50_000
    );
    let local = client.client_for_local_compaction().unwrap();
    assert_eq!(local.trigger, Some(17_000));
}

#[test]
fn automatic_compaction_sends_the_requested_input_token_trigger() {
    let client =
        AnthropicClient::new("k".into(), DEFAULT_BASE_URL.into()).with_compaction_trigger(267_000);
    let body = client.body(&Request {
        system: "",
        tools: &[],
        messages: &[],
    });
    assert_eq!(
        body["context_management"],
        json!({"edits":[{
            "type":"compact_20260112",
            "trigger":{"type":"input_tokens","value":267_000}
        }]})
    );
    assert!(client.request_betas(&body, true).contains(COMPACTION_BETA));
}

#[test]
fn overflow_only_compaction_does_not_send_server_compaction_options() {
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into())
        .with_compaction_trigger(217_000)
        .with_overflow_compaction();
    let body = client.body(&Request {
        system: "",
        tools: &[],
        messages: &[],
    });
    assert!(body.get("context_management").is_none());
    assert!(!client.request_betas(&body, true).contains(COMPACTION_BETA));
    let local = client.client_for_local_compaction().unwrap();
    assert_eq!(local.trigger, None);
    assert!(local.client.client_for_local_compaction().is_none());
}

#[test]
fn local_threshold_is_kept_without_server_compaction_options() {
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into())
        .with_local_compaction_trigger(1_800);
    let body = client.body(&Request {
        system: "",
        tools: &[],
        messages: &[],
    });
    assert!(body.get("context_management").is_none());
    assert!(!client.request_betas(&body, true).contains(COMPACTION_BETA));
    assert!(client.requires_local_compaction());
    let local = client.client_for_local_compaction().unwrap();
    assert_eq!(local.trigger, Some(1_800));
    assert!(!local.client.requires_local_compaction());
}

#[test]
fn disabling_auto_compaction_keeps_the_beta_for_prior_compaction_blocks() {
    let client = AnthropicClient::new("k".into(), DEFAULT_BASE_URL.into());
    let messages = [Message {
        role: Role::Assistant,
        blocks: vec![Block::Opaque {
            provider: noa_code_core::Provider::Anthropic,
            raw: json!({"type":"compaction","content":"Previous summary."}),
        }],
    }];
    let body = client.body(&Request {
        system: "",
        tools: &[],
        messages: &messages,
    });
    assert!(body.get("context_management").is_none());
    assert_eq!(
        body["messages"][0]["content"][0]["content"],
        "Previous summary."
    );
    assert!(client.request_betas(&body, true).contains(COMPACTION_BETA));
}
