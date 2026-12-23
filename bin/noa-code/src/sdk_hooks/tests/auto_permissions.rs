use super::*;

#[tokio::test]
async fn auto_mode_requires_a_terminal_for_critical_removal_even_with_preapproval() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let marker = cwd.join("keep.txt");
    std::fs::write(&marker, "fixture").unwrap();
    let mut hooks = auto_test_session(cwd, []);
    std::fs::write(
        cwd.join("hook.json"),
        json!({"hookSpecificOutput":{
            "hookEventName":"PreToolUse", "permissionDecision":"allow"
        }})
        .to_string(),
    )
    .unwrap();
    hooks.directories.configure_hooks(
        json!({"hooks":{"PreToolUse":[{
            "matcher":"Bash","hooks":[{"type":"command","command":"cat hook.json"}]
        }]}})
        .as_object()
        .unwrap(),
        true,
        cwd,
    );
    hooks
        .session
        .permissions
        .apply_sdk_updates(
            cwd,
            &json!([{
                "type":"addRules", "destination":"session", "behavior":"allow",
                "rules":[{"toolName":"Bash", "ruleContent":"rmdir ."}]
            }]),
        )
        .unwrap();
    let output = run_auto_test_shell(&hooks, "remove", "rmdir .").await;
    assert!(output.is_error);
    assert!(
        output.content.contains("terminal approval"),
        "{}",
        output.content
    );
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "fixture");
}

#[tokio::test]
async fn critical_removal_is_denied_without_a_prompt_after_three_unanswered_timeouts() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let mut hooks = auto_test_session(cwd, []);
    hooks.session.approval_terminal = true;
    hooks.session.print = false;
    noa_code_tools::with_approval(
        |request| {
            let ApprovalRequest::TimedTool {
                target,
                timed_out,
                countdown: ApprovalCountdown::CriticalRemoval,
            } = request
            else {
                panic!("critical removal must have a countdown");
            };
            assert!(target.contains("critical path"));
            assert!(target.contains("rmdir ."));
            if !target.contains("rmdir ./") {
                timed_out.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            false
        },
        async {
            for id in ["one", "two"] {
                let result = run_auto_test_shell(&hooks, id, "rmdir .").await;
                assert!(result.is_error);
                assert!(result.content.contains("timed out"), "{}", result.content);
            }
            let declined = run_auto_test_shell(&hooks, "declined", "rmdir ./").await;
            assert!(declined.is_error);
            assert!(
                !declined.content.contains("timed out"),
                "{}",
                declined.content
            );
            let third = run_auto_test_shell(&hooks, "three", "rmdir .").await;
            assert!(third.is_error);
            assert!(third.content.contains("timed out"), "{}", third.content);
        },
    )
    .await;
    let stopped = noa_code_tools::with_approval(
        |_| panic!("another removal prompt was shown"),
        run_auto_test_shell(&hooks, "four", "rmdir ."),
    )
    .await;
    assert!(stopped.is_error);
    assert!(
        stopped.content.contains("new user message"),
        "{}",
        stopped.content
    );
    hooks
        .session
        .permissions
        .apply_sdk_updates(
            cwd,
            &json!([{
                "type":"addRules", "destination":"session", "behavior":"ask",
                "rules":[{"toolName":"Bash","ruleContent":"rmdir ./"}]
            }]),
        )
        .unwrap();
    let explicit = noa_code_tools::with_approval(
        |request| {
            let ApprovalRequest::Tool { target, .. } = request else {
                panic!("an explicit ask rule must prompt without a countdown");
            };
            assert!(target.contains("rmdir ./"));
            false
        },
        run_auto_test_shell(&hooks, "explicit-ask", "rmdir ./"),
    )
    .await;
    assert!(explicit.is_error);
    assert!(!explicit.content.contains("new user message"));

    hooks.session.permissions.clone().reset_removal_timeouts();
    let next = noa_code_tools::with_approval(
        |request| {
            let ApprovalRequest::TimedTool {
                timed_out,
                countdown: ApprovalCountdown::CriticalRemoval,
                ..
            } = request
            else {
                panic!("a new user message should restore the countdown");
            };
            timed_out.store(true, std::sync::atomic::Ordering::Relaxed);
            false
        },
        run_auto_test_shell(&hooks, "next", "rmdir ."),
    )
    .await;
    assert!(next.is_error);
    assert!(
        next.content.contains("removal prompt timed out"),
        "{}",
        next.content
    );
}

#[tokio::test]
async fn critical_removal_timeouts_are_shared_between_monitor_and_bash_in_bypass_mode() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let mut hooks = auto_test_session(cwd, []);
    hooks.session.approval_terminal = true;
    hooks.session.print = false;
    hooks.session.auto_classifier = None;
    hooks
        .session
        .rules
        .set_mode(Some(ClaudePermissionMode::BypassPermissions))
        .unwrap();
    let (_, bash) = noa_code_tools::default_tools_with_plan_and_shell(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
        hooks.session.rules.clone(),
        None,
    );
    let monitor = crate::shell_mode::Monitor {
        bash: bash.unwrap(),
        tasks: hooks.session.background.clone(),
        max_ms: 1000,
        proxy: Default::default(),
        policy: Default::default(),
    };
    noa_code_tools::with_approval(
        |request| {
            let ApprovalRequest::TimedTool {
                timed_out,
                countdown: ApprovalCountdown::CriticalRemoval,
                ..
            } = request
            else {
                panic!("expected a timed critical removal prompt");
            };
            timed_out.store(true, std::sync::atomic::Ordering::Relaxed);
            false
        },
        async {
            for id in ["one", "two", "three"] {
                let result = run_test_tool(
                    &hooks,
                    id,
                    &monitor,
                    json!({"command":"rmdir .","description":"Fixture removal"}),
                )
                .await;
                assert!(result.is_error);
                assert!(
                    result.content.contains("removal prompt timed out"),
                    "{}",
                    result.content
                );
            }
        },
    )
    .await;
    let result = noa_code_tools::with_approval(
        |_| panic!("Bash must share the Monitor timeout limit"),
        run_auto_test_shell(&hooks, "four", "rmdir ."),
    )
    .await;
    assert!(result.is_error);
    assert!(
        result.content.contains("new user message"),
        "{}",
        result.content
    );
}

#[tokio::test]
async fn auto_mode_reviews_implicit_shell_permissions_and_reports_classifier_denials() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let mut hooks = configured_tool_hooks(
        cwd,
        json!({
            "permissions":{
                "allow":["Bash(printf denied)"],
                "deny":["Bash(printf forbidden)"],
                "ask":["Bash(printf confirmation)"]
            },
            "hooks":{"PermissionDenied":[{"matcher":"Bash","hooks":[{
                "type":"command",
                "command":"cat >> denials.jsonl; printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"PermissionDenied\",\"retry\":true}}'"
            }]}]}
        }),
    );
    hooks
        .session
        .permissions
        .restore_session(Some(ClaudePermissionMode::Auto), None)
        .unwrap();
    let mut settings = crate::settings::Settings::default();
    settings.directories = hooks.directories.clone();
    hooks.session.session_id = settings.directories.ensure_hook_session().unwrap();
    hooks.session.permissions = hooks
        .session
        .permissions
        .clone()
        .with_auto_mode(&settings, None);
    let policy = settings.auto_mode_policy(Some(&json!({
        "classifyAllShell":true,
        "hard_deny":["$defaults","Plain text must stay within the working repository"]
    })));
    hooks
        .session
        .rules
        .set_classify_all_shell(policy.classify_all_shell);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let replies = [
        r#"{"decision":"deny","reason":"Outside the user's request"}"#,
        r#"{"decision":"unknown"}"#,
        r#"{"decision":"allow"}"#,
        r#"{"decision":"allow"}"#,
        r#"{"decision":"deny","reason":"A hard rule still applies"}"#,
        r#"{"decision":"allow"}"#,
    ]
    .map(|text| Response {
        blocks: vec![Block::Text(text.into())],
        stop: StopReason::EndTurn,
        cached_input_tokens: None,
    });
    hooks.session.auto_classifier = Some(Classifier::new(
        Box::new(HookTestClient {
            replies: Mutex::new(replies.into()),
            requests: requests.clone(),
        }),
        "classifier-fixture".into(),
        hooks.session.background.clone(),
        policy,
    ));
    hooks.note_model_request(
        &Request {
            system: "Workspace review instructions.",
            tools: &[],
            messages: &[Message {
                role: Role::User,
                blocks: vec![Block::Text("Print the review result.".into())],
            }],
        },
        &[],
        false,
        &[],
    );
    let tools = noa_code_tools::default_tools_with_permissions(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
        hooks.session.rules.clone(),
    );
    let bash = tools
        .iter()
        .find(|tool| tool.spec().name == "bash")
        .unwrap();
    let spec = bash.spec();
    let cx = ToolContext { cwd: cwd.into() };
    let cases = [
        ("denied", "printf denied"),
        ("unresolved", "printf unresolved"),
        ("allowed", "printf approved"),
        ("ask", "printf confirmation"),
        ("rule", "printf forbidden"),
    ];
    let run_bash = async |id, command| {
        let input = json!({"command":command});
        let invocation = || ToolInvocation {
            id,
            spec: &spec,
            input: &input,
            batch_size: 1,
        };
        let preparation = hooks.prepare(invocation(), None).await;
        let work = async { (bash.run(input.clone(), &cx).await, None) };
        let (output, _, _) = hooks
            .run(invocation(), &preparation, None, Box::pin(work))
            .await;
        output
    };
    let mut results = Vec::new();
    for (id, command) in cases {
        results.push(run_bash(id, command).await);
    }
    assert!(results[0].content.contains("Outside the user's request"));
    assert!(results[0].content.contains("may retry this tool call"));
    assert!(
        results[1]
            .content
            .contains("could not evaluate this action")
    );
    assert!(!results[1].content.contains("may retry"));
    assert!(!results[2].is_error, "{}", results[2].content);
    assert_eq!(results[2].content, "exit: 0\napproved");
    assert!(results[3].is_error);
    assert!(results[4].is_error);
    let (session, entries) = hooks.session.permissions.recent_auto_denials().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].tool_use_id, "denied");
    assert!(
        !hooks
            .session
            .permissions
            .approve_auto_retry("previous session", entries[0].number)
    );
    assert!(
        hooks
            .session
            .permissions
            .approve_auto_retry(&session, entries[0].number)
    );
    assert_eq!(
        run_bash("other", "printf changed").await.content,
        "exit: 0\nchanged"
    );
    let retried = run_bash("retry", "printf denied").await;
    assert!(retried.is_error);
    assert!(retried.content.contains("A hard rule still applies"));
    assert_eq!(
        run_bash("again", "printf denied").await.content,
        "exit: 0\ndenied"
    );
    let seen = requests.lock().unwrap();
    assert_eq!(seen.len(), 6);
    let retries: Vec<_> = seen[3..]
        .iter()
        .map(|request| {
            let [Block::Text(request)] = request[0].blocks.as_slice() else {
                panic!("expected an auto mode review request");
            };
            serde_json::from_str::<Value>(request).unwrap()["user_approved_retry"].clone()
        })
        .collect();
    assert_eq!(retries, [Value::Null, json!(true), Value::Null]);
    let [Block::Text(request)] = seen[0][0].blocks.as_slice() else {
        panic!("expected an auto mode review request");
    };
    let request: Value = serde_json::from_str(request).unwrap();
    assert_eq!(
        request["context"]["history"][0]["user"],
        "Print the review result."
    );
    assert_eq!(request["tool_input"]["command"], "printf denied");
    assert!(
        request["policy"]["hard_deny"]
            .as_array()
            .is_some_and(|rules| !rules.is_empty())
    );
    assert_eq!(
        request["policy"]["hard_deny"][1],
        "Plain text must stay within the working repository"
    );
    let denials = std::fs::read_to_string(cwd.join("denials.jsonl")).unwrap();
    let denials: Vec<Value> = denials
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(denials.len(), 3);
    assert_eq!(denials[0]["permission_mode"], "auto");
    assert_eq!(denials[0]["tool_use_id"], "denied");
    assert_eq!(denials[0]["reason"], "Outside the user's request");
    assert_eq!(denials[1]["tool_use_id"], "unresolved");
    assert_eq!(denials[2]["tool_use_id"], "retry");
}
