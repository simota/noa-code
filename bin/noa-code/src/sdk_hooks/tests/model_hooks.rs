use super::*;

fn prompt_hook_provider(
    hooks: &ToolHooks,
    configured_model: Option<&'static str>,
    reply: &'static str,
) -> Arc<Mutex<Vec<Vec<Message>>>> {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    hooks.directories.configure_model_hooks(
        Arc::new(move |model, prompt_cache| {
            assert_eq!(model, configured_model);
            assert!(prompt_cache == noa_code_core::PromptCache::StaticPrefix);
            Ok((
                model.unwrap_or("claude-haiku-5-5").into(),
                Box::new(HookTestClient {
                    replies: Mutex::new(VecDeque::from([Response {
                        blocks: vec![Block::Text(reply.into())],
                        stop: StopReason::EndTurn,
                        cached_input_tokens: None,
                    }])),
                    requests: seen.clone(),
                }),
            ))
        }),
        crate::usage_view::Spend::default(),
        model_hook_workspace(hooks),
    );
    requests
}

fn model_hook_workspace(hooks: &ToolHooks) -> crate::configured_hooks::ModelHookWorkspace {
    crate::configured_hooks::ModelHookWorkspace {
        root: hooks.session.cwd.clone(),
        rules: hooks.session.rules.clone(),
        selection: crate::tool_selection::Selection::defaults(),
    }
}

#[tokio::test]
async fn prompt_hook_denies_the_write_and_ends_the_turn_by_default() {
    struct ToolObserver(ToolHooks);

    impl Observer for ToolObserver {
        fn on_text(&mut self, _: &str) {}
        fn on_tool_call(&mut self, _: &str, _: &Value) {}
        fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {}

        fn tool_interceptor(&self) -> Option<&dyn ToolInterceptor> {
            Some(&self.0)
        }
    }

    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let hooks = configured_tool_hooks(
        cwd,
        json!({"hooks":{"PreToolUse":[{"matcher":"Write","hooks":[{
            "type":"prompt","prompt":"Review $ARGUMENTS before writing.","model":"review-model"
        }]}]}}),
    );
    let review_requests = prompt_hook_provider(
        &hooks,
        Some("review-model"),
        r#"{"ok":false,"reason":"Write declined"}"#,
    );
    let tools = noa_code_tools::default_tools_with_permissions(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
        hooks.session.rules.clone(),
    );
    let agent_requests = Arc::new(Mutex::new(Vec::new()));
    let agent = Agent {
        client: Box::new(HookTestClient {
            replies: Mutex::new(VecDeque::from([
                Response {
                    blocks: vec![Block::ToolCall {
                        id: "write-1".into(),
                        name: "write".into(),
                        input: json!({"path":"fixture.txt","content":"example"}),
                    }],
                    stop: StopReason::ToolUse,
                    cached_input_tokens: None,
                },
                Response {
                    blocks: vec![Block::Text("Unexpected continuation".into())],
                    stop: StopReason::EndTurn,
                    cached_input_tokens: None,
                },
            ])),
            requests: agent_requests.clone(),
        }),
        fallback: None,
        tools,
        system: String::new(),
        system_update: Arc::default(),
        file_instructions: None,
        cx: ToolContext { cwd: cwd.into() },
        additional_directories: Vec::new(),
        max_turns: 3,
        retry: Retry::new(|duration| Box::pin(tokio::time::sleep(duration))),
    };
    let outcome = agent
        .run_from(
            Some("Write the example"),
            Vec::new(),
            None,
            &mut ToolObserver(hooks),
            None,
        )
        .await
        .unwrap();
    assert_eq!(outcome.stop, StopReason::Other(TOOL_HOOK_STOPPED.into()));
    assert_eq!(
        outcome.final_text,
        "Operation stopped by hook: Write declined"
    );
    assert!(!cwd.join("fixture.txt").exists());
    assert_eq!(agent_requests.lock().unwrap().len(), 1);
    let requests = review_requests.lock().unwrap();
    let [Block::Text(prompt)] = requests[0][0].blocks.as_slice() else {
        panic!("expected the event prompt");
    };
    let payload: Value = serde_json::from_str(
        prompt
            .strip_prefix("Review ")
            .unwrap()
            .strip_suffix(" before writing.")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        payload["tool_input"]["file_path"],
        json!(cwd.join("fixture.txt"))
    );
    assert_eq!(payload["tool_use_id"], "write-1");
}

#[tokio::test]
async fn prompt_hook_continues_after_rejection_when_requested_and_ignores_invalid_verdicts() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let spec = noa_code_core::ToolSpec {
        name: "write".into(),
        description: String::new(),
        input_schema: json!({"type":"object"}),
    };
    let input = json!({"path":"fixture.txt","content":"example"});
    for (reply, rejection, has_warning) in [
        (
            r#"{"ok":false,"reason":"Try a different file"}"#,
            Some("Try a different file"),
            false,
        ),
        (r#"{"ok":false,"reason":7}"#, None, true),
        (r#"{"ok":true}"#, None, false),
    ] {
        let hooks = configured_tool_hooks(
            cwd,
            json!({"hooks":{"PreToolUse":[{"matcher":"Write","hooks":[{
                "type":"prompt","prompt":"Check the write.","continueOnBlock":true
            }]}]}}),
        );
        prompt_hook_provider(&hooks, None, reply);
        let result = hooks
            .prepare(
                ToolInvocation {
                    id: "write-1",
                    spec: &spec,
                    input: &input,
                    batch_size: 1,
                },
                None,
            )
            .await;

        assert_eq!(result.rejection.as_deref(), rejection);
        assert_eq!(result.stop_after, None);
        assert!(!result.approved);
        assert_eq!(
            result
                .notices
                .iter()
                .any(|notice| notice["level"] == "warning"),
            has_warning
        );
    }
}

#[tokio::test]
async fn agent_hook_reads_evidence_and_rejects_a_write_without_ending_the_turn() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    std::fs::write(cwd.join("review.txt"), "Review is pending.").unwrap();
    std::fs::write(cwd.join("approval.txt"), "Restricted review data.").unwrap();
    let hooks = configured_tool_hooks(
        cwd,
        json!({
            "permissions":{"ask":["Read(./approval.txt)"]},
            "hooks":{"PreToolUse":[{"matcher":"Write","hooks":[{
                "type":"agent","prompt":"Review the change. $ARGUMENTS","continueOnBlock":false
            }]}]}
        }),
    );
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    hooks.directories.configure_model_hooks(
            Arc::new(move |_, prompt_cache| {
                assert!(prompt_cache == noa_code_core::PromptCache::Conversation);
                Ok(("review-model".into(), Box::new(HookTestClient {
                    replies: Mutex::new(VecDeque::from([
                        Response {
                            blocks: vec![
                                Block::ToolCall {
                                    id: "evidence".into(), name: "read".into(),
                                    input: json!({"path":"review.txt"}),
                                },
                                Block::ToolCall {
                                    id: "approval".into(), name: "read".into(),
                                    input: json!({"path":"approval.txt"}),
                                },
                                Block::ToolCall {
                                    id: "mutation".into(), name: "write".into(),
                                    input: json!({"path":"should-not-exist.txt","content":"example"}),
                                },
                            ],
                            stop: StopReason::ToolUse,
                            cached_input_tokens: None,
                        },
                        Response {
                            blocks: vec![Block::Text(r#"{"ok":false,"reason":"Review is pending."}"#.into())],
                            stop: StopReason::EndTurn,
                            cached_input_tokens: None,
                        },
                    ])),
                    requests: seen.clone(),
                })))
            }),
            crate::usage_view::Spend::default(),
            model_hook_workspace(&hooks),
        );
    let spec = noa_code_core::ToolSpec {
        name: "write".into(),
        description: String::new(),
        input_schema: json!({"type":"object"}),
    };
    let input = json!({"path":"example.txt","content":"example"});
    let checked = noa_code_tools::with_approval(
        |_| true,
        hooks.prepare(
            ToolInvocation {
                id: "parent-write",
                spec: &spec,
                input: &input,
                batch_size: 1,
            },
            None,
        ),
    )
    .await;
    assert_eq!(checked.rejection.as_deref(), Some("Review is pending."));
    assert_eq!(checked.stop_after, None);
    assert!(!cwd.join("should-not-exist.txt").exists());
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let results = &requests[1].last().unwrap().blocks;
    assert!(results.iter().any(|block| matches!(block,
        Block::ToolResult {call_id, content, is_error:false, ..}
            if call_id == "evidence" && content.contains("Review is pending.")
    )));
    assert!(results.iter().any(|block| matches!(block,
        Block::ToolResult {call_id, content, is_error:true, ..}
            if call_id == "approval" && !content.contains("Restricted review data.")
    )));
    assert!(results.iter().any(|block| matches!(block,
        Block::ToolResult {call_id, is_error:true, ..} if call_id == "mutation"
    )));
}

#[tokio::test]
async fn prompt_stop_hook_returns_feedback_unless_the_condition_is_impossible() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    for (reply, expected) in [
        (
            r#"{"ok":false,"reason":"Check a missing case"}"#,
            vec![hook_context(
                "Stop hook blocking reason",
                "Check a missing case",
            )],
        ),
        (
            r#"{"ok":false,"reason":"Missing access","impossible":true}"#,
            vec![],
        ),
    ] {
        let hooks = configured_tool_hooks(
            cwd,
            json!({"hooks":{"Stop":[{"hooks":[{"type":"prompt","prompt":"Check the answer."}]}]}}),
        );
        let requests = prompt_hook_provider(&hooks, None, reply);
        let feedback = hooks
            .before_stop(
                StopCheck {
                    active: false,
                    consecutive: 0,
                    last_assistant_message: "Latest answer",
                    messages: &[],
                },
                None,
            )
            .await;
        assert_eq!(feedback.context, expected);
        assert_eq!(feedback.stop_after, None);
        let requests = requests.lock().unwrap();
        let [Block::Text(prompt)] = requests[0][0].blocks.as_slice() else {
            panic!("expected the event prompt");
        };
        let payload: Value =
            serde_json::from_str(prompt.strip_prefix("Check the answer.\n\n").unwrap()).unwrap();
        assert_eq!(payload["last_assistant_message"], "Latest answer");
    }
}
