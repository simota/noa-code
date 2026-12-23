use super::*;

#[tokio::test]
async fn a_saved_teammate_can_handoff_while_waiting_for_its_next_assignment() {
    struct IdleModel;

    #[noa_code_core::async_trait]
    impl ModelClient for IdleModel {
        async fn send(
            &self,
            _: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            Ok(Response {
                blocks: vec![Block::Text("Ready for the next assignment".into())],
                stop: StopReason::EndTurn,
                cached_input_tokens: None,
            })
        }
    }

    let temp = noa_code_tools::tempdir().unwrap();
    let cwd = temp.path().canonicalize().unwrap();
    let team_dir = cwd.join("team-state");
    let team_id = random_session_id().unwrap();
    let tasks = background_tasks::Tasks::default();
    tasks
        .configure_team(team_dir.clone(), || Ok(team_id.clone()))
        .unwrap();
    let id = random_session_id().unwrap();
    let store = Store::new(cwd.join("agents"), "lead");
    let saved = SavedAgent {
        id: id.clone(),
        name: Some("reviewer".into()),
        teammate: true,
        ancestors: Vec::new(),
        max_turns: 2,
        auto_compact_window: None,
        explicit_effort: None,
        policy: 0,
        worktree: None,
        mcp: None,
        revival: None,
        fork_description: None,
        parent_tool_use_id: None,
        description: None,
        user_stopped: false,
    };
    let journal = store
        .create(
            &saved,
            SessionConfig {
                cwd: cwd.clone(),
                provider: "anthropic".into(),
                model: "claude-opus-4-6".into(),
                effort: "medium".into(),
                permissions: "default".into(),
                compaction: false,
                system: String::new(),
                agent: None,
            },
        )
        .unwrap();
    let mut agent = file_tools_agent(&cwd, "claude-opus-4-6");
    agent.client = Box::new(IdleModel);
    let worker_tasks = tasks.clone();
    let worker_store = store.clone();
    let output = tasks.launch_teammate(
        background_tasks::Spawn {
            id: id.clone(),
            description: "Review the changes".into(),
            name: saved.name.clone(),
            agent_type: "general-purpose".into(),
            ancestors: Vec::new(),
            depth: 1,
            limit: Some(1),
            transcript: Some(store.transcript(&id)),
            skill: None,
        },
        None,
        move |job| {
            Box::pin(async move {
                let mut saved = saved;
                let mut journal = journal;
                let observer = QuietAgent::new(
                    Some(job.interrupt.clone()),
                    Some(job),
                    false,
                    worker_tasks,
                    None,
                );
                run_saved(
                    &agent,
                    &mut saved,
                    "general-purpose",
                    Some("Review the changes"),
                    (Vec::new(), None),
                    (&worker_store, &mut journal),
                    (None, observer, None),
                )
                .await
            })
        },
    );
    assert!(!output.is_error, "{}", output.content);
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), tasks.wait_for_report())
            .await
            .unwrap()
    );
    let offer = tasks.offer_handoff(&BTreeMap::new()).unwrap();
    let task = "Review the second revision";
    tasks.teammates()[0]
        .send_user_prompt(task, vec![Block::Text(task.into())])
        .unwrap();
    let shutdown = tasks.request_teammate_shutdown("reviewer", Some("Wrap up after review"));
    let noa_code_core::ToolDisposition::Completed(Some(shutdown)) = shutdown.disposition else {
        panic!("expected a shutdown request");
    };
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), offer.ready())
            .await
            .unwrap()
    );
    let record = offer.agents[0].record();
    assert_eq!(record["id"], id);
    assert_eq!(record["teammate"]["idle"], true);
    let mail = &record["teammate"]["mail"];
    assert_eq!(mail["shutdown_request"], shutdown["request_id"]);
    assert!(
        mail["messages"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Wrap up after review")
    );
    let prompt = noa_code_agent::model_wire::decode_message(
        record["teammate"]["mail"]["prompts"][0]["message"].clone(),
    )
    .unwrap();
    assert_eq!(prompt.blocks, vec![Block::Text(task.into())]);
    let team = offer.team.as_ref().unwrap().record();
    assert_eq!(team["session"], team_id);
    assert!(
        team["notices"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Ready for the next assignment")
    );
    tasks.release_handoff(offer);
    tasks.close_team();
    assert!(!tasks.has_running_tasks());
    assert!(
        team_dir
            .join(format!("teams/session-{}/config.json", &team_id[..8]))
            .is_file()
    );
    let receiving = background_tasks::Tasks::default();
    receiving
        .configure_team(team_dir, || Ok(team_id.clone()))
        .unwrap();
    assert_eq!(
        receiving.team_session_id().as_deref(),
        Some(team_id.as_str())
    );
    let saved = noa_code_agent::Session::read(&store.transcript(&id)).unwrap();
    assert_eq!(saved.stop, Some(StopReason::EndTurn));
    assert_eq!(saved.messages.len(), 2);
    receiving.close_team();
}

#[tokio::test]
async fn carried_subagent_resumes_the_committed_tool_batch_without_replaying_it() {
    struct PauseAfterTool(Arc<Notify>);
    struct ContinueAfterTool(Vec<Message>);

    #[noa_code_core::async_trait]
    impl ModelClient for PauseAfterTool {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            if request.messages.len() == 1 {
                return Ok(Response {
                    blocks: vec![Block::ToolCall {
                        id: "once".into(),
                        name: "bash".into(),
                        input: json!({"command":"printf x >> launches"}),
                    }],
                    stop: StopReason::ToolUse,
                    cached_input_tokens: None,
                });
            }
            self.0.notify_one();
            std::future::pending().await
        }
    }

    #[noa_code_core::async_trait]
    impl ModelClient for ContinueAfterTool {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            assert_eq!(request.messages, self.0);
            assert!(
                matches!(&request.messages[2].blocks[..], [Block::ToolResult { call_id, .. }] if call_id == "once")
            );
            Ok(Response {
                blocks: vec![Block::Text("continued".into())],
                stop: StopReason::EndTurn,
                cached_input_tokens: None,
            })
        }
    }

    let root = noa_code_tools::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let store = Store::new(cwd.join("subagents"), "parent");
    let id = random_session_id().unwrap();
    let saved = SavedAgent {
        id: id.clone(),
        name: None,
        teammate: false,
        ancestors: Vec::new(),
        max_turns: 3,
        auto_compact_window: None,
        explicit_effort: None,
        policy: 0,
        worktree: None,
        mcp: None,
        revival: None,
        fork_description: None,
        parent_tool_use_id: None,
        description: None,
        user_stopped: false,
    };
    let config = SessionConfig {
        cwd: cwd.clone(),
        provider: "anthropic".into(),
        model: "claude-opus-4-6".into(),
        effort: "medium".into(),
        permissions: "full".into(),
        compaction: false,
        system: String::new(),
        agent: None,
    };
    let journal = store.create(&saved, config).unwrap();
    let tasks = background_tasks::Tasks::default();
    let reached = Arc::new(Notify::new());
    let mut agent = file_tools_agent(&cwd, "claude-opus-4-6");
    agent.client = Box::new(PauseAfterTool(reached.clone()));
    agent.max_turns = 3;
    let worker_tasks = tasks.clone();
    let worker_store = store.clone();
    let launch = tasks.launch(
        background_tasks::Spawn {
            id: id.clone(),
            description: "fixture".into(),
            agent_type: "fixture".into(),
            name: None,
            ancestors: Vec::new(),
            skill: None,
            depth: 1,
            limit: Some(1),
            transcript: Some(store.transcript(&id)),
        },
        move |job| {
            Box::pin(async move {
                let mut saved = saved;
                let mut journal = journal;
                let observer = QuietAgent::new(
                    Some(job.interrupt.clone()),
                    Some(job),
                    false,
                    worker_tasks,
                    None,
                );
                run_saved(
                    &agent,
                    &mut saved,
                    "fixture",
                    Some("original task"),
                    (Vec::new(), None),
                    (&worker_store, &mut journal),
                    (None, observer, None),
                )
                .await
            })
        },
    );
    assert!(!launch.is_error, "{}", launch.content);
    tokio::time::timeout(std::time::Duration::from_secs(3), reached.notified())
        .await
        .unwrap();
    let offer = tasks.offer_handoff(&Default::default()).unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(3), offer.ready())
            .await
            .unwrap()
    );
    drop(offer);
    tokio::time::timeout(std::time::Duration::from_secs(3), reached.notified())
        .await
        .unwrap();
    let offer = tasks.offer_handoff(&Default::default()).unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(3), offer.ready())
            .await
            .unwrap()
    );
    tasks.release_handoff(offer);
    let mut session = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            match SessionResume::open(&store.transcript(&id)) {
                Ok(session) => break session.activate().unwrap(),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    tokio::task::yield_now().await
                }
                Err(error) => panic!("{error}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(session.stop, Some(StopReason::Continue));
    let history = (std::mem::take(&mut session.messages), session.stop.take());
    let mut journal = session.into_journal();
    assert_eq!(journal.paused_turn_requests(), Some(2));
    let mut agent = file_tools_agent(&cwd, "claude-opus-4-6");
    agent.client = Box::new(ContinueAfterTool(history.0.clone()));
    let resumed = run_child_from(
        &agent,
        None,
        (Some(&id), "fixture"),
        history,
        QuietAgent::new(None, None, false, Default::default(), None),
        Some(&mut journal),
    )
    .await
    .unwrap();
    assert_eq!(resumed.stop, StopReason::EndTurn);
    assert_eq!(resumed.final_text, "continued");
    assert_eq!(fs::read_to_string(cwd.join("launches")).unwrap(), "x");
    assert!(!tasks.has_running_tasks());
}

#[tokio::test]
async fn the_receiving_delegator_restores_the_subagent_under_its_original_id() {
    let temp = noa_code_tools::tempdir().unwrap();
    let cwd = temp.path().canonicalize().unwrap();
    let delegator = revival_delegator(&cwd, &cwd.join("trust.json"), json!({}));
    let policy = delegator
        .settings
        .permissions
        .subagent_policy(delegator.permissions, &delegator.protected);
    let tasks = delegator.background.clone();
    let store = Store::new(cwd.join("subagents"), "parent");
    let id = random_session_id().unwrap();
    let kind = "general-purpose";
    let agent = SavedAgent {
        id: id.clone(),
        name: None,
        teammate: false,
        ancestors: Vec::new(),
        max_turns: 2,
        auto_compact_window: None,
        explicit_effort: None,
        policy,
        worktree: None,
        mcp: None,
        revival: None,
        fork_description: None,
        parent_tool_use_id: None,
        description: None,
        user_stopped: false,
    };
    let mut journal = store
        .create(
            &agent,
            SessionConfig {
                cwd: cwd.clone(),
                provider: "anthropic".into(),
                model: "claude-opus-4-6".into(),
                effort: "medium".into(),
                permissions: "workspace-write".into(),
                compaction: false,
                system: String::new(),
                agent: Some(SessionAgent {
                    name: kind.into(),
                    tools: Some(Vec::new()),
                    disallowed_tools: Vec::new(),
                }),
            },
        )
        .unwrap();
    journal
        .append(
            &Message {
                role: Role::User,
                blocks: vec![Block::Text("pending work".into())],
            },
            Some(&StopReason::Continue),
        )
        .unwrap();
    journal.pause_turn(1).unwrap();
    drop(journal);
    let followups = Followups::default();
    *followups.directory.lock().unwrap() = Some(store);
    let runner = delegator.attach(&mut Vec::new(), Vec::new(), Some(followups));
    let carried =
        background_tasks::agent_handoff::arrivals(vec![background_tasks::agent_handoff::Carried {
            id: id.clone(),
            ancestors: Vec::new(),
            description: "Resume fixture".into(),
            kind: kind.into(),
            skill: None,
            teammate: None,
        }])
        .pop()
        .unwrap();
    let launch = runner.receive_agent(carried, Vec::new(), None, None);
    assert!(
        !launch.is_error && launch.content.contains(&id),
        "{}",
        launch.content
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(5), tasks.wait_for_report())
            .await
            .unwrap()
    );
    let result = tasks.command(background_tasks::Command::Show(&id));
    assert!(result.contains("cannot build request"), "{result}");
}
