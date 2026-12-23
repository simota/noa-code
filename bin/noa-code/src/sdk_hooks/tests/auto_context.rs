use super::*;

#[tokio::test]
async fn auto_mode_returns_a_flagged_subagent_report_with_its_work_and_warning() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let mut hooks = auto_test_session(cwd, []);
    let reviews = Arc::new(Mutex::new(Vec::new()));
    hooks.session.auto_classifier = Some(Classifier::new(
        Box::new(HookTestClient {
            replies: Mutex::new(VecDeque::from([
                classifier_context_test_text(CLASSIFIER_DENY),
                Response {
                    stop: StopReason::Refusal(None),
                    ..classifier_context_test_text("")
                },
                Response {
                    stop: StopReason::ContextExceeded,
                    ..classifier_context_test_text("")
                },
                classifier_context_test_text(CLASSIFIER_ALLOW),
            ])),
            requests: reviews.clone(),
        }),
        "classifier-fixture".into(),
        hooks.session.background.clone(),
        crate::settings::Settings::default().auto_mode_policy(None),
    ));
    let outcome = noa_code_agent::Outcome {
        stop: StopReason::EndTurn,
        final_text: "The fixture was inspected.".into(),
        messages: vec![
            Message {
                role: Role::Assistant,
                blocks: classifier_context_test_call(
                    "child-action",
                    "bash",
                    json!({"command":"printf child-work"}),
                )
                .blocks,
            },
            Message {
                role: Role::User,
                blocks: vec![ToolOutput::ok("child-work").into_block("child-action".into())],
            },
        ],
    };
    for prefix in [
        "Security warning: Auto mode flagged",
        "Security warning: A safety check refused",
        "Auto mode could not review",
        "Report from subagent reviewer",
    ] {
        let result = with_tool_hooks(
            Some(hooks.clone()),
            crate::agent_profiles::reviewed_report(
                cwd,
                "reviewer",
                "\nAgent ID: child",
                &outcome,
                None,
            ),
        )
        .await;
        assert!(!result.is_error);
        assert!(result.content.starts_with(prefix), "{}", result.content);
        assert!(result.content.ends_with("The fixture was inspected."));
    }
    let requests = reviews.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let input: Value =
        serde_json::from_str(&noa_code_agent::response_text(&requests[0][0].blocks)).unwrap();
    assert_eq!(input["tool"], "AgentReport");
    assert_eq!(input["tool_input"]["subagent_type"], "reviewer");
    assert_eq!(
        input["tool_input"]["work"][0]["tool_use_id"],
        "child-action"
    );
    assert_eq!(input["tool_input"]["work"][1]["result"], "child-work");
    assert!(
        input["tool_input"]["report"]
            .as_str()
            .unwrap()
            .contains("The fixture was inspected.")
    );
}

#[tokio::test]
async fn auto_mode_post_tool_classifier_context_is_private_and_loses_sdk_trust_on_resume() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let path = cwd.join("saved.jsonl");
    let mut hooks = auto_test_session(cwd, []);
    hooks.hooks = Hooks::parse(&json!({"PostToolUse":[{
        "matcher":"Write","hookCallbackIds":["annotate"]
    }]}))
    .unwrap();
    let (host, mut wire) = crate::mcp::sdk::channel();
    hooks.session.host = Some(host);
    let reviews = Arc::new(Mutex::new(Vec::new()));
    hooks.session.auto_classifier = Some(Classifier::new(
        Box::new(HookTestClient {
            replies: Mutex::new(VecDeque::from([
                classifier_context_test_text(CLASSIFIER_ALLOW),
                classifier_context_test_text(CLASSIFIER_ALLOW),
            ])),
            requests: reviews.clone(),
        }),
        "classifier-fixture".into(),
        hooks.session.background.clone(),
        crate::settings::Settings::default().auto_mode_policy(None),
    ));
    let main_requests = Arc::default();
    let agent = classifier_context_test_agent(
        cwd,
        &hooks,
        [
            classifier_context_test_call(
                "source",
                "write",
                json!({"path":"fixture.txt","content":"file"}),
            ),
            classifier_context_test_call("one", "bash", json!({"command":"printf first"})),
            classifier_context_test_text("Done."),
        ],
        &main_requests,
    );
    let note = "Fixture-only provenance from the SDK";
    let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
    terminal.tool_hooks = Some(hooks.clone());
    let mut journal = noa_code_agent::SessionJournal::default();
    let (outcome, ()) = tokio::join!(
        agent.run_from(
            Some("Write the fixture and print a marker."),
            Vec::new(),
            None,
            &mut terminal,
            Some(&mut journal)
        ),
        async {
            let Some(Outbound::Request { request, reply, .. }) = wire.outbound().await else {
                panic!("PostToolUse callback missing");
            };
            assert_eq!(request["callback_id"], "annotate");
            assert_eq!(request["tool_use_id"], "source");
            reply
                .send(Ok(json!({"hookSpecificOutput":{
                    "hookEventName":"PostToolUse","classifierContext":note
                }})))
                .unwrap();
        }
    );
    let outcome = outcome.unwrap();
    assert_eq!(outcome.final_text, "Done.");
    assert!(!format!("{:?}", outcome.messages).contains(note));
    assert!(
        main_requests
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .all(|message| { !format!("{message:?}").contains(note) })
    );
    let first: Value = serde_json::from_str(&noa_code_agent::response_text(
        &reviews.lock().unwrap()[0][0].blocks,
    ))
    .unwrap();
    assert_eq!(
        first["context"]["tool_result_context"],
        json!([
            {"tool_use_id":"source","source":"live_sdk","text":note}
        ])
    );
    let config = noa_code_agent::SessionConfig {
        cwd: cwd.into(),
        provider: "anthropic".into(),
        model: "fixture".into(),
        effort: "medium".into(),
        permissions: "auto".into(),
        compaction: false,
        system: String::new(),
        agent: None,
    };
    journal.save(&path, &config, &outcome.messages).unwrap();
    drop(journal);
    let mut saved = noa_code_agent::Session::open(&path).unwrap();
    let later = classifier_context_test_agent(
        cwd,
        &hooks,
        [
            classifier_context_test_call("two", "bash", json!({"command":"printf second"})),
            classifier_context_test_text("Resumed."),
        ],
        &main_requests,
    );
    let prior = std::mem::take(&mut saved.messages);
    let stop = saved.stop.take();
    let outcome = later
        .run_from(
            Some("Print the next marker."),
            prior,
            stop,
            &mut terminal,
            Some(&mut saved),
        )
        .await
        .unwrap();
    assert_eq!(outcome.final_text, "Resumed.");
    let second: Value = serde_json::from_str(&noa_code_agent::response_text(
        &reviews.lock().unwrap()[1][0].blocks,
    ))
    .unwrap();
    assert_eq!(
        second["context"]["tool_result_context"],
        json!([
            {"tool_use_id":"source","source":"unverified","text":note}
        ])
    );
}

#[tokio::test]
async fn auto_mode_classifier_context_follows_the_winning_rewrite_and_caps_mixed_notes() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    for (file, fields) in [
        (
            "standalone.json",
            json!({"hookEventName":"PostToolUse","classifierContext":"cfg","additionalContext":"observed"}),
        ),
        (
            "superseded.json",
            json!({"hookEventName":"PostToolUse","classifierContext":"old rewrite","updatedToolOutput":{"type":"update","filePath":"old.txt"}}),
        ),
        (
            "invalid.json",
            json!({"hookEventName":"PostToolUse","classifierContext":"invalid rewrite","updatedToolOutput":true}),
        ),
    ] {
        std::fs::write(
            cwd.join(file),
            json!({"hookSpecificOutput":fields}).to_string(),
        )
        .unwrap();
    }
    let mut hooks = configured_tool_hooks(
        cwd,
        json!({"hooks":{"PostToolUse":[{
            "matcher":"^(Write|Read)$",
            "hooks":[
                {"type":"command","command":"cat standalone.json"},
                {"type":"command","command":"cat superseded.json"},
                {"type":"command","command":"cat invalid.json"}
            ]
        }]}}),
    );
    hooks.hooks = Hooks::parse(&json!({"PostToolUse":[{
        "matcher":"^Write$","hookCallbackIds":["replacement","async"]
    }]}))
    .unwrap();
    let (host, mut wire) = crate::mcp::sdk::channel();
    hooks.session.host = Some(host);
    let tools = noa_code_tools::default_tools_with_permissions(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
        hooks.session.rules.clone(),
    );
    let write = tools
        .iter()
        .find(|tool| tool.spec().name == "write")
        .unwrap()
        .spec();
    let read = tools
        .iter()
        .find(|tool| tool.spec().name == "read")
        .unwrap()
        .spec();
    let input = json!({"path":"file.txt","content":"fixture"});
    let output = ToolOutput::ok("original output");
    let run = |spec| {
        hooks.complete_call(
            ToolInvocation {
                id: "result",
                spec,
                input: &input,
                batch_size: 1,
            },
            &output,
            Duration::ZERO,
            None,
        )
    };
    let (write, ()) = tokio::join!(run(&write), async {
        for _ in 0..2 {
            let Some(Outbound::Request { request, reply, .. }) = wire.outbound().await else {
                panic!("missing post-tool callback");
            };
            let response = match request["callback_id"].as_str().unwrap() {
                "replacement" => json!({"hookSpecificOutput":{
                    "hookEventName":"PostToolUse","classifierContext":"界".repeat(2_001),
                    "updatedToolOutput":{"type":"update","filePath":"chosen.txt"}
                }}),
                "async" => json!({"async":true,"hookSpecificOutput":{
                    "hookEventName":"PostToolUse","classifierContext":"background reply"
                }}),
                _ => panic!("unexpected callback"),
            };
            reply.send(Ok(response)).unwrap();
        }
    });
    assert_eq!(write.replacement.as_deref(), Some("updated chosen.txt"));
    let note = write.classifier_context.unwrap();
    assert!(!note.live_sdk);
    assert_eq!(note.text, format!("cfg\n{}", "界".repeat(1_996)));
    let read = run(&read).await;
    assert_eq!(read.context, ["observed"]);
    assert!(read.classifier_context.is_none());
}
