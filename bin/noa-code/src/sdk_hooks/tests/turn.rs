use super::*;

#[tokio::test]
async fn sdk_teammate_idle_callback_receives_the_teammate_identity_and_applies_feedback() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let transcript = cwd.join("researcher.jsonl");
    let (host, mut wire) = crate::mcp::sdk::channel();
    let mut session = auto_test_session(cwd, []).session;
    session.host = Some(host);
    let hooks = Hooks::parse(&json!({
        "TeammateIdle":[{
            "matcher":"^never-matches$","hookCallbackIds":["review"],"onFailure":"block"
        }]
    }))
    .unwrap();
    assert!(!hooks.teammate_idle[0].block_on_failure);
    let hooks = hooks
        .tool_interceptor(false, &DirectorySettings::default(), || session)
        .expect("TeammateIdle registration must start a hook session")
        .for_subagent(
            Some("child-id"),
            "reviewer",
            cwd,
            Some(&transcript),
            false,
            Map::new(),
        )
        .unwrap();
    let respond = async {
        let Some(Outbound::Request { request, reply, .. }) = wire.outbound().await else {
            panic!("expected a TeammateIdle callback");
        };
        assert_eq!(request["subtype"], "hook_callback");
        assert_eq!(request["callback_id"], "review");
        assert!(request.get("tool_use_id").is_none());
        assert_eq!(request["input"]["hook_event_name"], "TeammateIdle");
        assert_eq!(request["input"]["teammate_name"], "researcher");
        assert_eq!(request["input"]["agent_id"], "child-id");
        assert_eq!(request["input"]["transcript_path"], json!(transcript));
        reply
            .send(Ok(
                json!({"decision":"block","reason":"Read the fixture again."}),
            ))
            .unwrap();
    };
    let mut feedback = HookFeedback::default();
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            hooks.before_teammate_idle("researcher", &mut feedback, None),
            respond,
        );
    })
    .await
    .unwrap();
    assert_eq!(
        feedback.context,
        [hook_context(
            "TeammateIdle hook blocking reason",
            "Read the fixture again."
        )]
    );
    assert!(feedback.end_context.is_empty());
}

#[test]
fn terminal_hook_sequences_reject_ordinary_text_and_unlisted_controls() {
    for sequence in [
        "\x07",
        "\x1b]2;見出し\x1b\\\x07",
        "\x1b]99;notification\x07\x1b]777;notice\x07",
    ] {
        assert!(valid_terminal_hook_sequence(sequence), "{sequence:?}");
    }
    for sequence in [
        "plain text",
        "\x1b[2J",
        "\x1b]2;missing terminator",
        "\x1b]52;c;clipboard\x07",
        "\x1b]2;title\x1b[2J\x07",
        "\x1b]2;title\x07trailing text",
        "\x1b]0;title\u{9c}",
    ] {
        assert!(!valid_terminal_hook_sequence(sequence), "{sequence:?}");
    }
}

#[tokio::test]
async fn post_tool_batch_command_receives_all_results_and_provides_context() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    std::fs::write(cwd.join("reply.json"), json!({
            "systemMessage":"batch reviewed",
            "hookSpecificOutput":{"hookEventName":"PostToolBatch","additionalContext":"reviewed together"}
        }).to_string()).unwrap();
    let hooks = configured_tool_hooks(
        cwd,
        json!({"hooks":{"PostToolBatch":[{
            "matcher":"disregarded",
            "hooks":[{"type":"command","command":"cat >> observed.json; cat reply.json"}]
        }]}}),
    );
    let calls = [
        BatchToolCall {
            id: "first".into(),
            name: "read".into(),
            input: json!({"path":"source.rs"}),
        },
        BatchToolCall {
            id: "second".into(),
            name: "read".into(),
            input: json!({"path":"missing.rs"}),
        },
    ];
    let results = Message {
        role: Role::User,
        blocks: vec![
            Block::ToolResult {
                call_id: "first".into(),
                content: "1\tfiltered result\n".into(),
                parts: Vec::new(),
                is_error: false,
            },
            Block::ToolResult {
                call_id: "second".into(),
                content: "read failed".into(),
                parts: Vec::new(),
                is_error: true,
            },
        ],
    };
    assert!(hooks.has_batch_hook());
    let feedback = hooks.complete_batch(&calls, &results, None).await;
    let observed: Value =
        serde_json::from_slice(&std::fs::read(cwd.join("observed.json")).unwrap()).unwrap();
    assert_eq!(
        observed,
        json!({
            "hook_event_name":"PostToolBatch", "session_id":"session", "cwd":cwd,
            "transcript_path":cwd.join("transcript.jsonl"), "permission_mode":"default",
            "tool_calls":[
                {"tool_name":"Read","tool_use_id":"first","tool_input":{"file_path":cwd.join("source.rs")},"tool_response":"1\tfiltered result\n"},
                {"tool_name":"Read","tool_use_id":"second","tool_input":{"file_path":cwd.join("missing.rs")},"tool_response":"read failed"},
            ]
        })
    );
    assert_eq!(
        feedback.context,
        [hook_context(
            "PostToolBatch hook context",
            "reviewed together"
        )]
    );
    assert_eq!(
        feedback.notices,
        [event("notice", "PostToolBatch says: batch reviewed".into())]
    );
    assert!(feedback.stop_after.is_none());
}

#[tokio::test]
async fn stop_command_uses_the_current_answer_and_respects_the_continuation_cap() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let hooks = configured_tool_hooks(
        cwd,
        json!({"hooks":{"Stop":[{
            "matcher":"ignored",
            "hooks":[{"type":"command","command":"cat > stop.json; printf 'review the answer' >&2; exit 2"}]
        }]}}),
    );
    let check = |consecutive| StopCheck {
        active: consecutive > 0,
        consecutive,
        last_assistant_message: "Latest answer",
        messages: &[],
    };
    let first = hooks.before_stop(check(0), None).await;
    assert_eq!(
        first.context,
        [hook_context(
            "Stop hook blocking reason",
            "review the answer"
        )]
    );
    let seen: Value =
        serde_json::from_slice(&std::fs::read(cwd.join("stop.json")).unwrap()).unwrap();
    assert_eq!(seen["last_assistant_message"], "Latest answer");
    assert_eq!(seen["stop_hook_active"], false);
    assert_eq!(seen["background_tasks"], json!([]));
    assert_eq!(seen["session_crons"], json!([]));
    let capped = hooks.before_stop(check(8), None).await;
    assert!(capped.context.is_empty());
    assert_eq!(
        capped.notices,
        [event(
            "warning",
            "Stop hook continuation limit reached (8).".into()
        )]
    );
}

#[tokio::test]
async fn stop_commands_finish_on_continue_false_or_a_broken_script() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    for (command, reason) in [
        (
            r#"printf '%s' '{"continue":false,"stopReason":"done here"}'; exit 2"#,
            Some("done here"),
        ),
        ("printf 'can not run: No Such File' >&2; exit 2", None),
        ("printf 'failure' >&2; exit 1", None),
    ] {
        let hooks = configured_tool_hooks(
            cwd,
            json!({"hooks":{"Stop":[{"hooks":[
                {"type":"command","command":command,"onFailure":"block"}
            ]}]}}),
        );
        let result = hooks
            .before_stop(
                StopCheck {
                    active: false,
                    consecutive: 0,
                    last_assistant_message: "Done",
                    messages: &[],
                },
                None,
            )
            .await;
        assert_eq!(result.stop_after.as_deref(), reason, "{command}");
        assert!(result.context.is_empty(), "{command}");
    }
}

#[tokio::test]
async fn stop_failure_command_receives_the_error_only_for_its_matcher() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let hooks = configured_tool_hooks(
        cwd,
        json!({"hooks":{"StopFailure":[
            {"matcher":"max_output_tokens","hooks":[{"type":"command","command":"cat > matched.json; exit 2"}]},
            {"matcher":"rate_limit","hooks":[{"type":"command","command":"cat > other.json"}]}
        ]}}),
    );
    hooks.stop_failure(StopFailure::MaxTokens, None).await;
    let seen: Value =
        serde_json::from_slice(&std::fs::read(cwd.join("matched.json")).unwrap()).unwrap();
    assert_eq!(seen["hook_event_name"], "StopFailure");
    assert_eq!(seen["error"], "max_output_tokens");
    assert_eq!(
        seen["last_assistant_message"],
        "API Error: Maximum output tokens reached"
    );
    assert!(!cwd.join("other.json").exists());
}

#[tokio::test]
async fn subagent_commands_match_the_agent_and_use_its_transcript() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let child_path = cwd.join("child.jsonl");
    let start_reply = json!({"hookSpecificOutput":{"hookEventName":"SubagentStart","additionalContext":"review constraints"}});
    std::fs::write(cwd.join("start-reply.json"), start_reply.to_string()).unwrap();
    let hooks = configured_tool_hooks(
        cwd,
        json!({"hooks":{
            "SubagentStart":[{"matcher":"^reviewer$","hooks":[{"type":"command","command":"cat > start.json; cat start-reply.json"}]}],
            "SubagentStop":[{"matcher":"^reviewer$","hooks":[{"type":"command","command":"cat > end.json; printf 'review once more' >&2; exit 2"}]}],
            "Stop":[{"hooks":[{"type":"command","command":"cat > parent-stop.json"}]}]
        }}),
    );
    let child = hooks
        .for_subagent(
            Some("child-id"),
            "reviewer",
            cwd,
            Some(&child_path),
            false,
            Map::new(),
        )
        .unwrap();
    assert_eq!(
        child.subagent_start(&[], None, None).await,
        [Block::ModelContext(hook_context(
            "SubagentStart hook context",
            "review constraints"
        ))]
    );
    let result = child
        .before_stop(
            StopCheck {
                active: false,
                consecutive: 0,
                last_assistant_message: "Reviewed",
                messages: &[],
            },
            None,
        )
        .await;
    assert_eq!(
        result.context,
        [hook_context(
            "SubagentStop hook blocking reason",
            "review once more"
        )]
    );
    let seen: Value =
        serde_json::from_slice(&std::fs::read(cwd.join("end.json")).unwrap()).unwrap();
    assert_eq!(seen["agent_type"], "reviewer");
    assert_eq!(seen["agent_id"], "child-id");
    assert_eq!(seen["transcript_path"], json!(cwd.join("transcript.jsonl")));
    assert_eq!(seen["agent_transcript_path"], json!(child_path));
    assert!(!cwd.join("parent-stop.json").exists());
}

#[tokio::test]
async fn post_tool_batch_command_controls_whether_the_model_continues() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let calls = [BatchToolCall {
        id: "read".into(),
        name: "read".into(),
        input: json!({"path":"source.rs"}),
    }];
    let results = Message {
        role: Role::User,
        blocks: vec![Block::ToolResult {
            call_id: "read".into(),
            content: "source".into(),
            parts: Vec::new(),
            is_error: false,
        }],
    };
    for (command, on_failure, stopped) in [
        (
            "printf 'batch rejected' >&2; exit 2",
            "continue",
            Some("batch rejected"),
        ),
        (
            r#"printf '%s' '{"decision":"block","reason":"review needed"}'"#,
            "continue",
            Some("review needed"),
        ),
        (
            r#"printf '%s' '{"continue":false,"stopReason":"stop now"}'; exit 2"#,
            "continue",
            Some("stop now"),
        ),
        ("printf 'plain text'", "block", None),
        ("printf 'crashed' >&2; exit 1", "continue", None),
        ("printf 'crashed' >&2; exit 1", "block", Some("crashed")),
        (
            "printf '{invalid}'",
            "block",
            Some("invalid command hook output"),
        ),
    ] {
        let hooks = configured_tool_hooks(
            cwd,
            json!({"hooks":{"PostToolBatch":[{"hooks":[{
                "type":"command","command":command,"onFailure":on_failure
            }]}]}}),
        );
        let feedback = hooks.complete_batch(&calls, &results, None).await;
        assert_eq!(
            feedback.stop_after.is_some(),
            stopped.is_some(),
            "{command}"
        );
        if let Some(reason) = stopped {
            assert!(feedback.stop_after.unwrap().contains(reason), "{command}");
        }
    }
}

#[test]
fn a_subagent_start_note_is_reused_until_compaction_replaces_its_message() {
    let context = hook_context("SubagentStart hook context", "Read the local guide.");
    let message = Message {
        role: Role::User,
        blocks: vec![Block::ModelContext(context.clone())],
    };
    let summary = Message {
        role: Role::Assistant,
        blocks: vec![Block::Opaque {
            provider: Provider::Anthropic,
            raw: json!({"type":"compaction","content":"Saved summary."}),
        }],
    };
    assert!(
        new_subagent_context(vec![context.clone()], std::slice::from_ref(&message), None)
            .is_empty()
    );
    assert_eq!(
        new_subagent_context(
            vec![context.clone(), context.clone()],
            &[message.clone(), summary],
            None
        ),
        [Block::ModelContext(context.clone())]
    );
    let mut journal = noa_code_agent::SessionJournal::default();
    journal
        .compact(1, "Replaced the old context.".into())
        .unwrap();
    assert_eq!(
        new_subagent_context(vec![context.clone()], &[message], journal.compaction()),
        [Block::ModelContext(context)]
    );
}

#[test]
fn stop_failure_classifies_structured_api_errors_and_stream_errors() {
    let http = |status, body: Value| ModelError::Http {
        status,
        body: body.to_string(),
        retry_after: None,
    };
    for (error, expected) in [
        (http(401, Value::Null), "authentication_failed"),
        (
            http(
                403,
                json!({"error":{"type":"permission_error","code":"oauth_org_not_allowed"}}),
            ),
            "oauth_org_not_allowed",
        ),
        (
            http(
                429,
                json!({"error":{"type":"rate_limit_error","details":{"error_code":"enforced_spend_limit_reached"}}}),
            ),
            "billing_error",
        ),
        (http(529, Value::Null), "server_error"),
        (
            ModelError::Unavailable("rate_limit_error: busy".into()),
            "rate_limit",
        ),
        (
            ModelError::Unavailable("OpenAI response failed: rate_limit_exceeded: busy".into()),
            "rate_limit",
        ),
        (
            ModelError::Protocol("invalid_request_error: malformed input".into()),
            "invalid_request",
        ),
        (
            ModelError::ContextOverflow("Prompt is too long".into()),
            "invalid_request",
        ),
        (ModelError::Transport("connection closed".into()), "unknown"),
    ] {
        assert_eq!(failure_kind(&error), expected, "{error}");
    }
    assert!(hooks::matches_error_event(
        "rate_limit|server_error",
        "server_error"
    ));
    assert!(!hooks::matches_error_event(
        "rate_limit,server_error",
        "server_error"
    ));
    assert!(hooks::matches_error_event(
        "^auth.*$",
        "authentication_failed"
    ));
}
