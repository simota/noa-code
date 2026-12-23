use super::*;

#[tokio::test]
async fn command_permission_request_can_approve_and_rewrite_a_tool_without_an_sdk_host() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let target = cwd.join("revised.txt");
    std::fs::write(cwd.join("approval.json"), json!({"hookSpecificOutput":{
            "hookEventName":"PermissionRequest",
            "decision":{"behavior":"allow","updatedInput":{"file_path":target,"content":"authorized"},
                "updatedPermissions":[{"type":"addRules","destination":"session","behavior":"deny",
                    "rules":[{"toolName":"Write","ruleContent":"./future.txt"}]}]}
        }}).to_string()).unwrap();
    let hooks = configured_tool_hooks(
        cwd,
        json!({
            "permissions":{"ask":["Write(./original.txt)"]},
            "hooks":{
                "PreToolUse":[{"matcher":"Read","hooks":[{"type":"command","command":"exit 0"}]}],
                "PermissionRequest":[{"matcher":"Write","hooks":[
                    {"type":"command","if":"Write(./original.txt)","command":"cat > request.json; cat approval.json"},
                    {"type":"command","if":"Write(./unrelated.txt)","command":"touch unrelated"}
                ]}]
            }
        }),
    );
    let tools = noa_code_tools::default_tools_with_permissions(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
        hooks.session.rules.clone(),
    );
    let tool = tools
        .iter()
        .find(|tool| tool.spec().name == "write")
        .unwrap();
    let input = json!({"path":"original.txt","content":"original"});
    let spec = tool.spec();
    let call = ToolInvocation {
        id: "write-1",
        spec: &spec,
        input: &input,
        batch_size: 1,
    };
    let cx = noa_code_core::ToolContext {
        cwd: cwd.to_owned(),
    };
    let (output, _, metadata) = hooks
        .run(
            call,
            &ToolPreparation::default(),
            None,
            Box::pin(async { (tool.run(input.clone(), &cx).await, None) }),
        )
        .await;
    assert!(!output.is_error, "{}", output.content);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "authorized");
    assert!(!cwd.join("original.txt").exists() && !cwd.join("unrelated").exists());
    assert_eq!(metadata.updated_input.unwrap()["path"], json!(target));
    let seen: Value =
        serde_json::from_slice(&std::fs::read(cwd.join("request.json")).unwrap()).unwrap();
    assert_eq!(
        seen["tool_input"]["file_path"],
        json!(cwd.join("original.txt"))
    );
    assert!(seen.get("tool_use_id").is_none());
    let later = tool
        .run(json!({"path":"future.txt","content":"later"}), &cx)
        .await;
    assert!(later.is_error && later.content.contains("denied by Claude Code settings"));
    assert!(!cwd.join("future.txt").exists());
}

#[tokio::test]
async fn permission_request_uses_local_approval_when_the_hook_returns_no_decision() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    for (command, policy, allowed) in [
        ("printf 'exit two' >&2; exit 2", "block", true),
        ("printf 'hook failure' >&2; exit 1", "block", false),
        ("printf 'hook failure' >&2; exit 1", "continue", true),
        ("exit 0", "continue", true),
    ] {
        let hooks = configured_tool_hooks(
            cwd,
            json!({"hooks":{
                "PermissionRequest":[{"matcher":"Write","hooks":[{
                    "type":"command","command":command,"onFailure":policy
                }]}],
            }}),
        );
        let input = json!({"path":"example.txt","content":"test"});
        let result = noa_code_tools::with_approval(
            |_| true,
            hooks.ask("write", "write-1", &input, AskOptions::default(), None),
        )
        .await;
        assert_eq!(result.is_ok(), allowed, "{command} / {policy}");
    }
}

#[tokio::test]
async fn a_declined_terminal_approval_tells_the_model_the_user_declined() {
    fn decline(_: ApprovalRequest<'_>) -> bool {
        approval_choices::record_answered();
        false
    }
    let workspace = noa_code_tools::tempdir().unwrap();
    let hooks = configured_tool_hooks(
        workspace.path(),
        json!({"hooks":{"PermissionRequest":[{"matcher":"Write","hooks":[
            {"type":"command","command":"exit 0"}
        ]}]}}),
    );
    let input = json!({"path":"example.txt","content":"test"});
    let ((answered, unanswered), _) =
        Box::pin(approval_choices::collect_decisions(false, false, async {
            let answered = noa_code_tools::with_approval(
                decline,
                Box::pin(hooks.ask("write", "write-1", &input, AskOptions::default(), None)),
            )
            .await;
            let unanswered = noa_code_tools::with_approval(
                |_| false,
                Box::pin(hooks.ask("write", "write-2", &input, AskOptions::default(), None)),
            )
            .await;
            (answered, unanswered)
        }))
        .await;
    assert_eq!(answered.err().as_deref(), Some(USER_DECLINED));
    assert_eq!(
        unanswered.err().as_deref(),
        Some("Tool requires permission, but no permission decision was available")
    );
}

#[tokio::test]
async fn permission_request_wins_against_the_host_and_reviews_a_new_ask_rule() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let original = cwd.join("original.txt");
    let revised = cwd.join("revised.txt");
    let mut rules = PermissionRules::default();
    rules
        .add_settings(
            &cwd,
            &cwd,
            false,
            json!({"permissions":{"ask":["Write(./revised.txt)"]}})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    let rules = Arc::new(rules);
    let mode = PermissionMode::WorkspaceWrite;
    let tools = noa_code_tools::default_tools_with_permissions(
        mode,
        |_| false,
        ProtectedPaths::default(),
        rules.clone(),
    );
    let tool = tools
        .iter()
        .find(|tool| tool.spec().name == "write")
        .unwrap();
    let hooks = Hooks::parse(&json!({
        "PermissionRequest":[{"matcher":"^Write$","hookCallbackIds":["review"]}]
    }))
    .unwrap();
    let (host, mut wire) = crate::mcp::sdk::channel();
    let hooks = hooks
        .tool_interceptor(true, &DirectorySettings::default(), || ToolSession {
            host: Some(host),
            session_id: "session".into(),
            transcript_path: cwd.join("transcript.jsonl"),
            cwd: cwd.clone(),
            permissions: permission_controls::Controls::new(
                rules.clone(),
                mode,
                "default",
                false,
                (false, false),
                Arc::default(),
                Vec::new(),
            ),
            rules,
            permission_host: true,
            mcp_permission_prompt: None,
            deny_unanswered_permissions: false,
            approve: |_| false,
            print: true,
            approval_terminal: false,
            mcp: mcp::Connections::default(),
            agent_type: None,
            background: background_tasks::Tasks::default(),
            stop_hook_cap: 8,
            auto_classifier: None,
            auto_fallback: Arc::default(),
            auto_compaction: false,
            compaction_disabled: false,
        })
        .unwrap();
    let cx = noa_code_core::ToolContext { cwd };
    let input = json!({"path":"original.txt","content":"original"});
    let spec = tool.spec();
    let preparation = ToolPreparation::default();
    let metadata = ToolInvocation {
        id: "write-1",
        spec: &spec,
        input: &input,
        batch_size: 1,
    };
    let execution = hooks.run(
        metadata,
        &preparation,
        None,
        Box::pin(async { (tool.run(input.clone(), &cx).await, None) }),
    );
    let respond = async {
        let Some(Outbound::Request {
            id,
            request,
            reply: initial_host,
            ..
        }) = wire.outbound().await
        else {
            panic!("SDK host approval request missing");
        };
        assert_eq!(request["subtype"], "can_use_tool");
        let Some(Outbound::Request {
            request,
            reply: hook,
            ..
        }) = wire.outbound().await
        else {
            panic!("PermissionRequest hook callback missing");
        };
        assert_eq!(request["subtype"], "hook_callback");
        assert_eq!(request["callback_id"], "review");
        assert!(request.get("tool_use_id").is_none());
        assert!(request["input"].get("tool_use_id").is_none());
        assert_eq!(request["input"]["tool_input"]["file_path"], json!(original));
        hook.send(Ok(json!({"hookSpecificOutput":{
            "hookEventName":"PermissionRequest","decision":{"behavior":"allow",
                "updatedInput":{"file_path":revised,"content":"approved by host"},
                "updatedPermissions":[{"type":"addRules","destination":"session",
                    "behavior":"allow","rules":[{"toolName":"Write","ruleContent":"./next.txt"}]}]}
        }})))
        .unwrap();
        let Some(Outbound::Cancel(cancelled)) = wire.outbound().await else {
            panic!("initial host request remained active");
        };
        assert_eq!(cancelled, id);
        assert!(initial_host.send(Ok(json!({"behavior":"deny"}))).is_err());
        let Some(Outbound::Request {
            request,
            reply: review,
            ..
        }) = wire.outbound().await
        else {
            panic!("rewritten input bypassed its ask rule");
        };
        assert_eq!(request["subtype"], "can_use_tool");
        assert_eq!(request["tool_use_id"], "write-1");
        assert_eq!(request["input"]["file_path"], json!(revised));
        assert!(!original.exists() && !revised.exists());
        review.send(Ok(json!({"behavior":"allow"}))).unwrap();
    };
    let ((output, _, run), ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(execution, respond)
    })
    .await
    .unwrap();
    assert!(!output.is_error, "{output:?}");
    assert!(!original.exists());
    assert_eq!(
        std::fs::read_to_string(&revised).unwrap(),
        "approved by host"
    );
    assert_eq!(run.updated_input.unwrap()["path"], json!(revised));
    let output = tool
        .run(json!({"path":"next.txt","content":"next"}), &cx)
        .await;
    assert!(!output.is_error, "{output:?}");
    assert_eq!(
        std::fs::read_to_string(cx.cwd.join("next.txt")).unwrap(),
        "next"
    );
}
