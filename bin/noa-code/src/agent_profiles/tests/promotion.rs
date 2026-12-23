use super::*;

#[tokio::test]
async fn a_promoted_subagent_keeps_its_start_hook_and_identity() {
    promoted_subagent_keeps_its_start_hook_and_identity(false).await;
}

#[tokio::test]
async fn a_promoted_worker_subagent_keeps_its_start_hook_and_identity() {
    promoted_subagent_keeps_its_start_hook_and_identity(true).await;
}

async fn promoted_subagent_keeps_its_start_hook_and_identity(background_worker: bool) {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let mut delegator = revival_delegator(&cwd, &cwd, json!({}));
    delegator.interactive = !background_worker;
    delegator.live_background = !background_worker;
    delegator.background_worker = background_worker;
    let delegator = Arc::new(delegator);
    let tasks = delegator.background.clone();
    let mut directories = settings::DirectorySettings::default();
    let settings = json!({"hooks":{"SubagentStart":[{
        "hooks":[{"type":"command","command":"sh ./start-hook.sh"}]
    }]}});
    directories.configure_hooks(settings.as_object().unwrap(), true, &cwd);
    fs::write(
        cwd.join("start-hook.sh"),
        "cat > child.json\nprintf 'started\\n' >> starts\nwhile [ ! -f release ]; do sleep .02; done\ntouch finished\n",
    ).unwrap();
    let rules = delegator.settings.permissions.clone();
    let hooks = sdk_hooks::Hooks::default().tool_interceptor(false, &directories, || {
        sdk_hooks::ToolSession {
            host: None,
            session_id: "fixture-session".into(),
            transcript_path: cwd.join("parent.jsonl"),
            cwd: cwd.clone(),
            permissions: crate::permission_controls::Controls::new(
                rules.clone(),
                delegator.permissions,
                "default",
                false,
                (false, false),
                Default::default(),
                Vec::new(),
            ),
            rules,
            permission_host: false,
            mcp_permission_prompt: None,
            deny_unanswered_permissions: false,
            approve: delegator.approve,
            print: false,
            approval_terminal: false,
            mcp: Default::default(),
            agent_type: None,
            background: tasks.clone(),
            stop_hook_cap: 0,
            auto_classifier: None,
            auto_fallback: Default::default(),
            auto_compaction: false,
            compaction_disabled: false,
        }
    });
    let parent = Interrupt::default();
    let tool = delegator.tool(DelegationScope {
        tools: Arc::new([]),
        model: None,
        remaining: 1,
        worktree: None,
        followups: None,
        can_send: false,
        interrupt: Some(parent.clone()),
        ancestors: Vec::new(),
        plan: false,
    });
    let context = ToolContext { cwd: cwd.clone() };
    let invoked = tokio::spawn(sdk_hooks::with_tool_hooks(hooks, async move {
        tool.run(
            json!({
                "description":"Wait in the start hook",
                "prompt":"Continue once the fixture releases you.",
                "subagent_type":"general-purpose",
            }),
            &context,
        )
        .await
    }));
    let started = cwd.join("starts");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !started.is_file() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "SubagentStart did not run"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let hook: Value = serde_json::from_slice(&fs::read(cwd.join("child.json")).unwrap()).unwrap();
    let id = hook["agent_id"].as_str().unwrap();
    assert!(tasks.promote_foreground_agents());
    let output = tokio::time::timeout(Duration::from_secs(3), invoked)
        .await
        .unwrap()
        .unwrap();
    assert!(!output.is_error, "{}", output.content);
    assert!(output.content.contains(id), "{}", output.content);
    assert!(!cwd.join("finished").exists());
    parent.request();
    fs::write(cwd.join("release"), "").unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(3), tasks.wait_for_report())
            .await
            .unwrap()
    );
    assert!(cwd.join("finished").is_file());
    assert_eq!(fs::read_to_string(started).unwrap(), "started\n");
}
