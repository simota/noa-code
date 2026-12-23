use super::*;

#[tokio::test]
async fn send_message_revives_the_same_teammate_and_appends_to_its_saved_history() {
    let area = noa_code_tools::tempdir().unwrap();
    let cwd = area.path().canonicalize().unwrap();
    let delegator = revival_delegator(&cwd, &cwd.join("trust.json"), json!({}));
    let lead_model = delegator.model.clone();
    let tasks = delegator.background.clone();
    let lead = random_session_id().unwrap();
    let team_path = cwd
        .join("state/teams")
        .join(format!("session-{}", &lead[..8]));
    tasks
        .configure_team(cwd.join("state"), || Ok(lead))
        .unwrap();
    let followups = Followups::default();
    let store = Store::new(cwd.join("subagents"), "parent");
    *followups.directory.lock().unwrap() = Some(store.clone());
    let mut tools = Vec::new();
    delegator.attach(&mut tools, Vec::new(), Some(followups.clone()));
    let context = ToolContext { cwd };
    let launch = tools
        .iter()
        .find(|tool| tool.spec().name == "Agent")
        .unwrap();
    let send = tools
        .iter()
        .find(|tool| tool.spec().name == "SendMessage")
        .unwrap();
    let launched = launch
        .run(
            json!({
                "description":"Review the first request",
                "prompt":"Initial request with a unique marker.",
                "name":"reviewer"
            }),
            &context,
        )
        .await;
    assert!(!launched.is_error, "{}", launched.content);
    let settle = async || {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while tasks.wait_for_report().await {
                tasks.notifications();
            }
        })
        .await
        .unwrap();
    };
    settle().await;
    let id = tasks.stopped_teammate_id("reviewer").unwrap();
    let path = store.transcript(&id);
    let (first, prior_session) = store.reopen_teammate(&id).unwrap();
    assert_eq!(first.name.as_deref(), Some("reviewer"));
    let prior = prior_session.snapshot().messages.clone();
    drop(prior_session);
    assert!(prior.iter().flat_map(|message| &message.blocks).any(|block| {
        matches!(block, Block::Text(text) if text.contains("Initial request with a unique marker."))
    }));

    let failing_inbox = team_path.join("inboxes/reviewer.json");
    fs::create_dir_all(&failing_inbox).unwrap();
    let rejected = send
        .run(
            json!({"to":"reviewer","message":"The mailbox must reject this."}),
            &context,
        )
        .await;
    assert!(rejected.is_error, "{}", rejected.content);
    assert!(rejected.content.contains("inbox"));
    assert!(!tasks.has_running_tasks());
    let roster: Value =
        serde_json::from_slice(&fs::read(team_path.join("config.json")).unwrap()).unwrap();
    assert_eq!(roster["members"].as_array().unwrap().len(), 1);
    fs::remove_dir(&failing_inbox).unwrap();

    *lead_model.write().unwrap() = ("claude-sonnet-4-6".into(), "low".into());
    let revived = send
        .run(json!({"to":id,"message":"Take a <second> look."}), &context)
        .await;
    assert!(!revived.is_error, "{}", revived.content);
    assert!(revived.content.contains(&id));
    settle().await;
    let (_, restarted) = store.reopen_teammate(&id).unwrap();
    assert_eq!(restarted.path(), path);
    let messages = &restarted.snapshot().messages;
    assert_eq!(&messages[..prior.len()], &prior);
    assert!(messages[prior.len()..].iter().flat_map(|message| &message.blocks).any(|block| {
        matches!(block, Block::Text(text) if text.contains("Take a &lt;second&gt; look.") && text.contains("does not grant user permission"))
    }));
    let report = tasks.command(background_tasks::Command::Show(&id));
    assert_eq!(report.matches("Transcript:").count(), 1, "{report}");
    let prior = messages.clone();
    drop(restarted);

    let mut destination =
        revival_delegator(&context.cwd, &context.cwd.join("trust.json"), json!({}));
    destination.interactive = false;
    *destination.model.write().unwrap() = ("claude-haiku-4-5".into(), "low".into());
    move_team(&tasks, &destination.background, context.cwd.join("state"));
    let tasks = destination.background.clone();
    let followups = Followups::default();
    *followups.directory.lock().unwrap() = Some(store.clone());
    let mut tools = Vec::new();
    destination.attach(&mut tools, Vec::new(), Some(followups.clone()));
    let send = tools
        .iter()
        .find(|tool| tool.spec().name == "SendMessage")
        .unwrap();
    let revived = send
        .run(
            json!({"to":"reviewer","message":"Continue after the handoff."}),
            &context,
        )
        .await;
    assert!(!revived.is_error, "{}", revived.content);
    assert!(revived.content.contains(&id));
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while tasks.wait_for_report().await {
            tasks.notifications();
        }
    })
    .await
    .unwrap();
    let (_, moved) = store.reopen_teammate(&id).unwrap();
    assert_eq!(moved.path(), path);
    assert_eq!(moved.snapshot().config.model, "claude-opus-4-6");
    assert_eq!(moved.snapshot().config.effort, "medium");
    let messages = &moved.snapshot().messages;
    assert_eq!(&messages[..prior.len()], &prior);
    assert!(
        messages[prior.len()..]
            .iter()
            .flat_map(|message| &message.blocks)
            .any(|block| {
                matches!(block, Block::Text(text) if text.contains("Continue after the handoff."))
            })
    );
    drop(moved);

    tasks.reset().await;
    followups.clear();
    *followups.directory.lock().unwrap() = Some(store);
    let missing = send
        .run(
            json!({"to":id,"message":"From another lead conversation."}),
            &context,
        )
        .await;
    assert!(missing.is_error, "{}", missing.content);
    assert!(!tasks.has_running_tasks());
}

#[test]
fn a_revived_workspace_definition_requires_live_trust_for_its_exact_root() {
    let area = noa_code_tools::tempdir().unwrap();
    let root = area.path().canonicalize().unwrap();
    let cwd = root.join("workspace");
    let agents = cwd.join(".claude/agents");
    fs::create_dir_all(&agents).unwrap();
    fs::create_dir(cwd.join(".git")).unwrap();
    fs::write(
        agents.join("reviewer.md"),
        "---\nname: reviewer\ndescription: Review changes\ntools: Read\n---\nUse the workspace review checklist.",
    )
    .unwrap();
    let trust = root.join("trust.json");
    let update = |trusted: &Path| {
        fs::write(
            &trust,
            json!({"projects":{trusted.to_string_lossy():{"hasTrustDialogAccepted":true}}})
                .to_string(),
        )
        .unwrap()
    };
    update(&root);
    let delegator = revival_delegator(&cwd, &trust, json!({}));
    let controller = Revival {
        name: "reader".into(),
        kind: "reviewer".into(),
        profile: Some("reviewer".into()),
        description: "Review".into(),
        source: AgentSource::Workspace,
        workspace_root: Some(cwd.clone()),
        cwd: cwd.clone(),
        worktree: None,
        model: ParentModel {
            model: "claude-opus-4-6".into(),
            effort: "medium".into(),
            explicit_effort: None,
        },
        parent_tool_use_id: None,
        history: RevivalHistory::Memory(MemoryRevival::default()),
    };
    let (fallback, notice) = delegator.revival_definition(&controller);
    assert!(notice.unwrap().contains("no saved trust"));
    assert!(fallback.prompt.is_empty());
    assert_eq!(fallback.tools, Some(Vec::new()));

    update(&cwd);
    assert!(delegator.catalog.trusts_workspace_root(&cwd));
    assert!(delegator.refresh_profiles().contains_key("reviewer"));
    let (definition, notice) = delegator.revival_definition(&controller);
    assert!(notice.is_none(), "{notice:?}");
    assert_eq!(definition.prompt, "Use the workspace review checklist.");
    assert_eq!(definition.tools, Some(vec!["Read".into()]));
}

#[tokio::test]
async fn a_running_peer_can_revive_a_teammate_without_its_own_delegation_scope() {
    let area = noa_code_tools::tempdir().unwrap();
    let cwd = area.path().canonicalize().unwrap();
    let delegator = revival_delegator(
        &cwd,
        &cwd.join("trust.json"),
        json!({"ask":["Agent(general-purpose)"]}),
    );
    let tasks = delegator.background.clone();
    let lead_id = random_session_id().unwrap();
    let state = cwd.join("state");
    let mailbox = state
        .join("teams")
        .join(format!("session-{}", &lead_id[..8]))
        .join("inboxes/reviewer.json");
    tasks.configure_team(state, || Ok(lead_id)).unwrap();
    let followups = Followups::default();
    let store = Store::new(cwd.join("subagents"), "parent");
    *followups.directory.lock().unwrap() = Some(store.clone());
    let mut tools = Vec::new();
    let lead = delegator.attach(&mut tools, Vec::new(), Some(followups));
    let context = ToolContext { cwd };
    let wait_for_report = async || {
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(5), tasks.wait_for_report())
                .await
                .unwrap()
        );
        tasks.notifications();
    };
    let launched = tools
        .iter()
        .find(|tool| tool.spec().name == "Agent")
        .unwrap()
        .run(
            json!({"description":"Review","prompt":"Check the first draft.","name":"reviewer"}),
            &context,
        )
        .await;
    assert!(!launched.is_error, "{}", launched.content);
    wait_for_report().await;
    let target = tasks.stopped_teammate_id("reviewer").unwrap();

    let peer_id = random_session_id().unwrap();
    let (stop_peer, peer_stopped) = tokio::sync::oneshot::channel();
    let launched = tasks.launch_teammate(
        background_tasks::Spawn {
            id: peer_id.clone(),
            description: "Verify".into(),
            name: Some("verifier".into()),
            agent_type: "general-purpose".into(),
            ancestors: Vec::new(),
            depth: 1,
            limit: Some(2),
            transcript: None,
            skill: None,
        },
        None,
        |_| {
            Box::pin(async {
                peer_stopped.await.unwrap();
                ToolOutput::ok("Peer finished.")
            })
        },
    );
    assert!(!launched.is_error, "{}", launched.content);
    let peer = DelegationScope {
        ancestors: vec![peer_id],
        remaining: 0,
        followups: None,
        ..lead.scope.clone()
    };
    let send = lead
        .delegator
        .message_tool(peer, Some(TeamMessageRole::Teammate), Some(lead.scope));
    let message = json!({"to":"reviewer","message":"Please check the <revision>."});
    let rules = &lead.delegator.settings.permissions;
    let revived = rules
        .with_teammate_mode(|_| Some(ClaudePermissionMode::DontAsk), async {
            assert!(!rules.permits_agent("general-purpose"));
            send.run(message.clone(), &context).await
        })
        .await;
    assert!(!revived.is_error, "{}", revived.content);
    assert!(revived.content.contains(&target));
    wait_for_report().await;
    let (saved, session) = store.reopen_teammate(&target).unwrap();
    assert!(saved.ancestors.is_empty(), "{:?}", saved.ancestors);
    assert!(session.snapshot().messages.iter().flat_map(|message| &message.blocks).any(|block| {
        matches!(block, Block::Text(text) if text.contains("from teammate verifier") && text.contains("&lt;revision&gt;") && text.contains("does not grant user permission"))
    }));
    let messages: Value = serde_json::from_slice(&fs::read(&mailbox).unwrap()).unwrap();
    assert_eq!(messages[0]["from"], "verifier");
    assert_eq!(messages[0]["text"], "Please check the <revision>.");

    stop_peer.send(()).unwrap();
    wait_for_report().await;
    let rejected = send.run(message, &context).await;
    assert!(rejected.is_error, "{}", rejected.content);
    assert!(
        rejected
            .content
            .contains("sending teammate is no longer active")
    );
    assert!(!tasks.has_running_tasks());
    let unchanged: Value = serde_json::from_slice(&fs::read(mailbox).unwrap()).unwrap();
    assert_eq!(messages, unchanged);
}

#[tokio::test]
async fn send_message_reuses_the_teammates_worktree_and_restores_its_original_base() {
    let area = noa_code_tools::tempdir().unwrap();
    let root = area.path().canonicalize().unwrap();
    let cwd = root.join("project");
    let definitions = cwd.join(".claude/agents");
    fs::create_dir_all(&definitions).unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(&cwd)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let commit = |subject: &str| {
        git(&["add", "tracked.txt"]);
        git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            subject,
        ]);
    };
    git(&["init", "-q"]);
    fs::write(cwd.join("tracked.txt"), "original base\n").unwrap();
    commit("original base");
    fs::write(
        definitions.join("reviewer.md"),
        "---\nname: reviewer\ndescription: Review changes\nisolation: worktree\n---\nReview the worktree.",
    )
    .unwrap();
    let trust = root.join("trust.json");
    fs::write(
        &trust,
        json!({"projects":{cwd.to_str().unwrap():{"hasTrustDialogAccepted":true}}}).to_string(),
    )
    .unwrap();
    let delegator = revival_delegator(&cwd, &trust, json!({}));
    let tasks = delegator.background.clone();
    tasks
        .configure_team(root.join("state"), random_session_id)
        .unwrap();
    let followups = Followups::default();
    let store = Store::new(root.join("subagents"), "parent");
    *followups.directory.lock().unwrap() = Some(store.clone());
    let mut tools = Vec::new();
    delegator.attach(&mut tools, Vec::new(), Some(followups));
    let context = ToolContext { cwd: cwd.clone() };
    let wait_for_report = async || {
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(5), tasks.wait_for_report())
                .await
                .unwrap()
        );
        tasks.notifications()
    };
    let launched = tools
        .iter()
        .find(|tool| tool.spec().name == "Agent")
        .unwrap()
        .run(
            json!({"description":"Review","prompt":"Review the initial base.","name":"reviewer","subagent_type":"reviewer"}),
            &context,
        )
        .await;
    assert!(!launched.is_error, "{}", launched.content);
    wait_for_report().await;
    let id = tasks.stopped_teammate_id("reviewer").unwrap();
    let (saved, session) = store.reopen_teammate(&id).unwrap();
    let prior = session.snapshot().messages.clone();
    drop(session);
    let checkout = saved.worktree.unwrap();
    let work = checkout.root.join("tracked.txt");
    assert_eq!(checkout.origin, cwd);
    fs::write(&work, "uncommitted teammate edit\n").unwrap();

    let mut destination = revival_delegator(&cwd, &trust, json!({}));
    destination.interactive = false;
    move_team(&tasks, &destination.background, root.join("state"));
    let tasks = destination.background.clone();
    let followups = Followups::default();
    *followups.directory.lock().unwrap() = Some(store.clone());
    let mut tools = Vec::new();
    destination.attach(&mut tools, Vec::new(), Some(followups));
    let wait_for_report = async || {
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(5), tasks.wait_for_report())
                .await
                .unwrap()
        );
        tasks.notifications()
    };
    let send = tools
        .iter()
        .find(|tool| tool.spec().name == "SendMessage")
        .unwrap();
    let renewed = send
        .run(
            json!({"to":"reviewer","message":"Review the edit."}),
            &context,
        )
        .await;
    assert!(!renewed.is_error, "{}", renewed.content);
    assert!(
        !renewed
            .content
            .contains("Its agent definition was not restored"),
        "{}",
        renewed.content
    );
    wait_for_report().await;
    let (mut saved, session) = store.reopen_teammate(&id).unwrap();
    let second = session.snapshot().messages.clone();
    drop(session);
    assert_eq!(&second[..prior.len()], &prior);
    assert!(
        second[prior.len()..]
            .iter()
            .flat_map(|message| &message.blocks)
            .any(|block| {
                matches!(block, Block::Text(text) if text.contains("Review the edit."))
            })
    );
    assert_eq!(
        fs::read_to_string(&work).unwrap(),
        "uncommitted teammate edit\n"
    );

    fs::write(&work, "original base\n").unwrap();
    let binding = saved.worktree.as_mut().unwrap();
    let lease = binding.acquire(&cwd).unwrap();
    assert!(matches!(
        lease.finish(true).unwrap(),
        worktree::Cleanup::Removed
    ));
    binding.mark_removed();
    store.update(&saved).unwrap();
    assert!(!checkout.root.exists());
    fs::write(cwd.join("tracked.txt"), "advanced main checkout\n").unwrap();
    commit("new base");

    fs::create_dir(&checkout.root).unwrap();
    let queued = send
        .run(
            json!({"to":"reviewer","message":"Workspace is occupied."}),
            &context,
        )
        .await;
    assert!(!queued.is_error, "{}", queued.content);
    let reports = wait_for_report().await;
    assert!(
        reports
            .iter()
            .any(|report| report.contains("path is now in use")),
        "{reports:?}"
    );
    let (_, session) = store.reopen_teammate(&id).unwrap();
    assert_eq!(session.snapshot().messages, second);
    drop(session);
    fs::remove_dir(&checkout.root).unwrap();

    let renewed = send
        .run(
            json!({"to":id,"message":"Revisit the original base."}),
            &context,
        )
        .await;
    assert!(!renewed.is_error, "{}", renewed.content);
    wait_for_report().await;
    let (saved, session) = store.reopen_teammate(&id).unwrap();
    let third = &session.snapshot().messages;
    assert_eq!(&third[..second.len()], &second);
    assert!(
        third[second.len()..]
            .iter()
            .flat_map(|message| &message.blocks)
            .any(|block| {
                matches!(block, Block::Text(text) if text.contains("Revisit the original base."))
            })
    );
    let binding = saved.worktree.unwrap();
    assert_eq!(binding.root, checkout.root);
    assert_eq!(session.snapshot().config.cwd, checkout.root);
    assert_eq!(fs::read_to_string(work).unwrap(), "original base\n");
    assert_eq!(
        fs::read_to_string(cwd.join("tracked.txt")).unwrap(),
        "advanced main checkout\n"
    );
}

#[test]
fn a_split_teammate_uses_the_profile_prompt_and_the_session_compaction_window() {
    let mut definition = AgentDefinition::builtin("general-purpose").unwrap();
    definition.prompt = "Review the integration changes.".into();
    definition.auto_compact_window = Some(120_000);
    assert_eq!(
        agent_profile_context(&definition, true, true),
        (definition.prompt.clone(), None)
    );
    assert_eq!(
        agent_profile_context(&definition, true, false),
        (
            format!("{HARNESS_PROMPT}\n\n{}", definition.prompt),
            Some(120_000)
        )
    );
    assert_eq!(
        agent_profile_context(&definition, false, false),
        (definition.prompt.clone(), Some(120_000))
    );
    definition.prompt.clear();
    assert_eq!(
        agent_profile_context(&definition, true, true),
        (HARNESS_PROMPT.into(), None)
    );
}
