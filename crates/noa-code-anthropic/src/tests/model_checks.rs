use super::*;

#[tokio::test]
async fn model_confirmation_sends_only_a_one_token_probe_and_caches_success() {
    let mut client =
        AnthropicClient::new(String::new(), "https://gateway.example.test/base".into())
            .with_auth_token("fixture-bearer".into())
            .with_extra_body(
                json!({"model":"wrong","stream":true,"max_tokens":9000})
                    .as_object()
                    .unwrap()
                    .clone(),
            );
    client.model = "tenant/fixture[1M]".into();
    let inspect = |builder: reqwest::RequestBuilder| {
        let request = builder.build().unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(
            request.url().as_str(),
            "https://gateway.example.test/base/v1/messages?beta=true"
        );
        assert_eq!(request.headers()["authorization"], "Bearer fixture-bearer");
        assert_eq!(request.headers()["anthropic-beta"], "context-1m-2025-08-07");
        assert_eq!(
            serde_json::from_slice::<Value>(request.body().unwrap().as_bytes().unwrap()).unwrap(),
            json!({
                "model":"tenant/fixture", "max_tokens":1,
                "messages":[{"role":"user","content":"hi"}]
            })
        );
    };
    let failure = client
        .confirm_model_using(|builder| {
            inspect(builder);
            std::future::ready(Err(ModelError::Http {
                status: 404,
                body: json!({"error":{"type":"not_found_error","message":"model: tenant/fixture"}})
                    .to_string(),
                retry_after: None,
            }))
        })
        .await
        .unwrap_err();
    assert!(failure.is_model_not_found(Some("tenant/fixture")));
    client
        .confirm_model_using(|builder| {
            inspect(builder);
            std::future::ready(Ok(()))
        })
        .await
        .unwrap();
    client
        .confirm_model_using(|_| async { panic!("successful confirmation must be cached") })
        .await
        .unwrap();
}

#[test]
fn model_unavailability_requires_evidence_for_the_requested_model() {
    let model = "claude-opus-4-7";
    let availability = ModelAvailability::default();
    for (status, kind, code, message, expected) in [
        (
            404,
            "not_found_error",
            None,
            "model: claude-opus-4-7",
            Some(ModelUnavailability::NotFound),
        ),
        (
            404,
            "not_found_error",
            None,
            "model 'claude-opus-4-7' not found",
            Some(ModelUnavailability::NotFound),
        ),
        (
            404,
            "not_found_error",
            Some("model_not_found"),
            "The requested model was not found",
            Some(ModelUnavailability::NotFound),
        ),
        (
            403,
            "permission_error",
            None,
            "Access to this model requires an access grant your request does not have.",
            Some(ModelUnavailability::AccessDenied),
        ),
        (404, "not_found_error", None, "Workspace not found", None),
        (
            404,
            "not_found_error",
            None,
            "model: claude-sonnet-4-6",
            None,
        ),
        (
            404,
            "not_found_error",
            Some("thread_not_found"),
            "model: claude-opus-4-7",
            None,
        ),
        (
            403,
            "permission_error",
            None,
            "This API key does not have permission for this endpoint.",
            None,
        ),
        (
            429,
            "rate_limit_error",
            None,
            "model: claude-opus-4-7",
            None,
        ),
    ] {
        let error = ModelError::Http {
            status,
            body: json!({"error":{"type":kind,"code":code,"message":message}}).to_string(),
            retry_after: None,
        };
        availability.record_response(model, Err(&error));
        assert_eq!(availability.unavailable(model), expected, "{error}");
        availability.record_response(model, Ok(()));
        assert!(availability.unavailable(model).is_none());
    }
}

#[tokio::test]
async fn generation_responses_record_and_clear_model_retention_rejections() {
    let availability = ModelAvailability::default();
    let mut client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into())
        .with_model_availability(availability.clone());
    client.model = "claude-fable-5-2".into();
    let request = Request {
        system: "",
        tools: &[],
        messages: &[],
    };
    let rejected = || {
        std::future::ready(Err::<(), _>(ModelError::Http {
            status: 400,
            body: json!({"type": "error", "error": {
                "type": "invalid_request_error",
                "message": "In order to access this model, your organization or workspace must have data retention enabled."
            }})
            .to_string(),
            retry_after: None,
        }))
    };
    assert!(
        client
            .post_model_request(&request, "/count_tokens", None, |_| rejected())
            .await
            .is_err()
    );
    assert!(availability.unavailable(&client.model).is_none());
    assert!(
        client
            .post_model_request(&request, "", None, |_| rejected())
            .await
            .is_err()
    );
    assert_eq!(
        availability.unavailable(&client.model),
        Some(ModelUnavailability::RequiresDataRetention)
    );
    assert!(availability.unavailable(DEFAULT_MODEL).is_none());
    client
        .post_model_request(&request, "", None, |_| std::future::ready(Ok(())))
        .await
        .unwrap();
    assert!(availability.unavailable(&client.model).is_none());
}
