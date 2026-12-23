use super::*;

#[tokio::test]
async fn fast_rate_limit_retries_the_same_request_at_standard_speed() {
    let spec = |name: &str| ToolSpec {
        name: name.into(),
        description: name.into(),
        input_schema: json!({"type":"object"}),
    };
    let definitions = [spec("mcp__fixture__list")];
    let catalog = ToolSearchCatalog {
        search_name: "ToolSearch",
        definitions: &definitions,
    };
    let request = Request {
        system: "Rules",
        tools: &[spec("ToolSearch")],
        messages: &[Message {
            role: Role::User,
            blocks: vec![Block::Text("Show the available records.".into())],
        }],
    };
    let cooldown = FastModeCooldown::default();
    let geography = Arc::new(Mutex::new("us"));
    let read = geography.clone();
    let mut client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into())
        .with_fast_mode(Some(cooldown.clone()))
        .with_extra_body_reader(Some(Arc::new(move || {
            Map::from_iter([("inference_geo".into(), json!(*read.lock().unwrap()))])
        })));
    client.model = "claude-opus-5".into();
    let earliest_retry = Instant::now() + Duration::from_secs(60);
    let mut responses = [
        Err(ModelError::Http {
            status: 429,
            body: "fast rate limit exceeded".into(),
            retry_after: Some(Duration::from_secs(60)),
        }),
        Ok("standard response"),
    ]
    .into_iter();
    let mut sent = Vec::new();
    let (reply, _, _) = client
        .post_model_request(&request, "", Some(catalog), |builder| {
            let request = builder.build().unwrap();
            let body = serde_json::from_slice::<Value>(request.body().unwrap().as_bytes().unwrap())
                .unwrap();
            let betas = request.headers()["anthropic-beta"]
                .to_str()
                .unwrap()
                .to_owned();
            sent.push((body, betas));
            *geography.lock().unwrap() = "global";
            std::future::ready(responses.next().unwrap())
        })
        .await
        .unwrap();
    assert_eq!(reply, "standard response");
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].0["speed"], "fast");
    assert_eq!(sent[0].0["inference_geo"], "us");
    assert_eq!(sent[0].0["tools"][1]["defer_loading"], true);
    assert!(sent[0].1.contains(FAST_MODE_BETA));
    assert!(!sent[1].1.contains(FAST_MODE_BETA));
    let mut expected = sent[0].0.clone();
    expected.as_object_mut().unwrap().remove("speed");
    assert_eq!(sent[1].0, expected);
    assert_eq!(client.body(&request)["inference_geo"], "global");
    assert!(cooldown.until().unwrap() >= earliest_retry);

    let mut rebuilt = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into())
        .with_fast_mode(Some(cooldown.clone()));
    rebuilt.effort = "low".into();
    assert!(rebuilt.body(&request).get("speed").is_none());
    *cooldown.0.lock().unwrap() = Some(Instant::now());
    assert_eq!(rebuilt.body(&request)["speed"], "fast");
}

#[tokio::test]
async fn an_organization_spend_limit_does_not_pause_fast_mode() {
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    let cooldown = FastModeCooldown::default();
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into())
        .with_fast_mode(Some(cooldown.clone()));
    let mut replies = [Err::<(), _>(ModelError::Http {
        status: 429,
        body: json!({
            "type": "error",
            "error": {
                "type": "rate_limit_error",
                "details": {"error_code": "enforced_spend_limit_reached"}
            }
        })
        .to_string(),
        retry_after: None,
    })]
    .into_iter();
    let result = client
        .post_model_request(&request, "", None, |_| {
            std::future::ready(
                replies
                    .next()
                    .expect("only one request for spending limits"),
            )
        })
        .await;
    assert!(matches!(result, Err(ModelError::Http { status: 429, .. })));
    assert!(cooldown.until().is_none());
}

#[tokio::test]
async fn ordinary_rate_limit_after_fast_fallback_is_returned_to_the_caller() {
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    let cooldown = FastModeCooldown::default();
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into())
        .with_fast_mode(Some(cooldown.clone()));
    let mut responses = [
        Err::<(), _>(ModelError::Http {
            status: 529,
            body: "fast mode overloaded".into(),
            retry_after: None,
        }),
        Err(ModelError::Http {
            status: 429,
            body: "standard rate limit exceeded".into(),
            retry_after: Some(Duration::from_secs(120)),
        }),
    ]
    .into_iter();
    let earliest_retry = Instant::now() + FAST_RETRY_DELAY;
    let reply = client
        .post_model_request(&request, "", None, |_| {
            std::future::ready(responses.next().unwrap())
        })
        .await
        .unwrap_err();
    assert!(
        matches!(reply, ModelError::Http { status: 429, body, .. } if body == "standard rate limit exceeded")
    );
    assert!(responses.next().is_none());
    assert!(cooldown.until().unwrap() >= earliest_retry);
}

#[test]
fn fast_mode_is_sent_only_for_supported_generation_requests() {
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into());
    assert!(client.body(&request).get("speed").is_none());
    let mut client = client.with_fast_mode(Some(FastModeCooldown::default()));
    assert_eq!(client.body(&request)["speed"], "fast");
    assert!(client.request_body(&request).get("speed").is_none());
    assert!(
        !client
            .request_betas(&client.body(&request), true)
            .contains(FAST_MODE_BETA)
    );

    client.model = "claude-opus-5".into();
    let body = client.body(&request);
    assert_eq!(body["speed"], "fast");
    assert!(client.request_betas(&body, true).contains(FAST_MODE_BETA));
    assert!(
        !client
            .request_betas(&client.request_body(&request), false)
            .contains(FAST_MODE_BETA)
    );

    client.model = "claude-sonnet-5-5".into();
    assert!(client.body(&request).get("speed").is_none());
}
