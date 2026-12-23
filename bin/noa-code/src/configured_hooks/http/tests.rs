use super::*;

#[test]
fn empty_parent_http_hook_lists_require_an_explicit_url_and_header_variable() {
    let policy = HookRuntime::default();
    let parent = json!({"allowedHttpHookUrls":[],"httpHookAllowedEnvVars":[]});
    policy.configure_parent_http(parent.as_object());
    let hook = HttpHook::parse(
        &json!({
            "type":"http", "url":"https://hooks.example.test/review",
            "allowedEnvVars":["FIXTURE"], "headers":{"X-Fixture":"$FIXTURE"}
        }),
        policy.clone(),
        false,
    )
    .unwrap();
    let client = Client::builder().build().unwrap();
    let request = || {
        hook.request(&client, b"{}", Duration::from_secs(1), |_| {
            Some("sample".into())
        })
        .unwrap()
    };
    assert!(!hook.allowed());
    assert_eq!(request().headers()["x-fixture"], "");
    let managed = json!({"allowedHttpHookUrls":["https://hooks.example.test/*"]});
    let ordinary = json!({"httpHookAllowedEnvVars":["FIXTURE"]});
    policy.replace_http_settings(
        [
            (managed.as_object().unwrap(), true),
            (ordinary.as_object().unwrap(), false),
        ],
        parent.as_object(),
    );
    assert!(hook.allowed());
    assert_eq!(request().headers()["x-fixture"], "sample");
}

#[test]
fn http_hook_posts_the_event_and_expands_only_permitted_variables() {
    let policy = HookRuntime::default();
    policy.add_settings(
        json!({"httpHookAllowedEnvVars":["HOOK_TOKEN","HOOK_TEAM","ANTHROPIC_API_KEY","CLAUDE_CODE_SESSION_ACCESS_TOKEN","AWS_BEARER_TOKEN_BEDROCK"]})
            .as_object()
            .unwrap(),
        true,
    );
    policy.add_settings(
        json!({"httpHookAllowedEnvVars":["HOOK_TOKEN","HOOK_TEAM","ANTHROPIC_API_KEY","CLAUDE_CODE_SESSION_ACCESS_TOKEN","AWS_BEARER_TOKEN_BEDROCK","PROHIBITED"]})
            .as_object().unwrap(),
        false,
    );
    let hook = HttpHook::parse(&json!({
        "type":"http","url":"https://hooks.example.test/review","timeout":8,
        "allowedEnvVars":["HOOK_TOKEN","HOOK_TEAM","ANTHROPIC_API_KEY","CLAUDE_CODE_SESSION_ACCESS_TOKEN","AWS_BEARER_TOKEN_BEDROCK","PROHIBITED"],
        "headers":{"Authorization":"Bearer $HOOK_TOKEN","X-Policy":"${HOOK_TEAM}:$PROHIBITED:$UNLISTED:$ANTHROPIC_API_KEY:$AWS_BEARER_TOKEN_BEDROCK:$CLAUDE_CODE_SESSION_ACCESS_TOKEN"},
    }), policy, false).unwrap();
    let body = br#"{"hook_event_name":"PreToolUse","tool_name":"Read"}"#;
    let resolve = |name: &str| {
        Some(
            match name {
                "HOOK_TOKEN" => "fixture",
                "HOOK_TEAM" => "docs",
                _ => "do-not-send",
            }
            .to_owned(),
        )
    };
    let request = hook
        .request(
            &Client::builder().build().unwrap(),
            body,
            Duration::from_secs(600),
            resolve,
        )
        .unwrap();
    assert_eq!(request.method(), reqwest::Method::POST);
    assert_eq!(request.url().path(), "/review");
    assert_eq!(request.timeout(), Some(&Duration::from_secs(8)));
    assert_eq!(request.body().unwrap().as_bytes(), Some(body.as_slice()));
    assert_eq!(request.headers()[CONTENT_TYPE], "application/json");
    assert_eq!(request.headers()["authorization"], "Bearer fixture");
    assert!(request.headers()["authorization"].is_sensitive());
    assert_eq!(request.headers()["x-policy"], "docs:::::");
}

#[test]
fn eval_http_hooks_keep_case_variables_and_exclude_model_auth_environment() {
    let runtime = HookRuntime::default();
    let hook = HttpHook::parse(
        &json!({
            "type":"http",
            "url":"https://hooks.example.test/check",
            "allowedEnvVars":["EVAL_FIXTURE","ANTHROPIC_FOUNDRY_AUTH_TOKEN"],
            "headers":{"X-Case":"$EVAL_FIXTURE","X-Provider":"$ANTHROPIC_FOUNDRY_AUTH_TOKEN"},
        }),
        runtime.clone(),
        false,
    )
    .unwrap();
    let client = Client::builder().build().unwrap();
    let request = || {
        hook.request(&client, b"{}", Duration::from_secs(1), |_| {
            Some("synthetic".into())
        })
        .unwrap()
    };
    assert_eq!(request().headers()["x-provider"], "synthetic");
    runtime.isolate_eval_environment();
    let request = request();
    assert_eq!(request.headers()["x-case"], "synthetic");
    assert_eq!(request.headers()["x-provider"], "");
}

#[test]
fn http_hook_url_policies_match_hostnames_and_keep_path_case() {
    let policy = HookRuntime::default();
    policy.add_settings(
        json!({"allowedHttpHookUrls":["https://HOOKS.example.test./reviews/*"]})
            .as_object()
            .unwrap(),
        true,
    );
    let enabled = |url| {
        HttpHook::parse(&json!({"type":"http","url":url}), policy.clone(), true)
            .unwrap()
            .allowed()
    };
    assert!(enabled("https://hooks.example.test/reviews/a"));
    assert!(!enabled("https://hooks.example.test/Reviews/a"));
    assert!(!enabled("https://hooks.example.test.other.test/reviews/a"));
    assert!(!enabled("http://hooks.example.test/reviews/a"));
    policy.add_settings(
        json!({"allowedHttpHookUrls":[]}).as_object().unwrap(),
        false,
    );
    assert!(enabled("https://hooks.example.test/reviews/a"));
}

#[test]
fn http_hook_response_requires_an_event_valid_json_object() {
    let valid = |output: &Value| crate::sdk_hooks::valid_output("PreToolUse", output);
    let verdict = json!({"hookSpecificOutput":{
        "hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"fixture policy"
    }});
    assert_eq!(
        decode_body(verdict.to_string().as_bytes(), valid).unwrap(),
        verdict
    );
    assert_eq!(decode_body(b"\n", valid).unwrap(), json!({}));
    assert!(decode_body(b"plain response", valid).is_err());
    assert!(decode_body(b"[]", valid).is_err());
    assert!(
        decode_body(
            br#"{"hookSpecificOutput":{"hookEventName":"PostToolUse"}}"#,
            valid
        )
        .is_err()
    );
}
