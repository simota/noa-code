use super::*;

#[tokio::test]
async fn cancelled_forks_require_a_user_followup_until_the_user_resumes_them() {
    struct WaitingFork(Arc<tokio::sync::Notify>);

    #[noa_code_core::async_trait]
    impl ModelClient for WaitingFork {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            let [Block::Text(prompt)] = request.messages.last().unwrap().blocks.as_slice() else {
                panic!("expected a fork prompt");
            };
            if prompt.ends_with("Wait for a stop.") {
                self.0.notify_one();
                return std::future::pending().await;
            }
            Ok(Response {
                blocks: vec![Block::Text(format!(
                    "Received {}",
                    prompt.lines().last().unwrap()
                ))],
                stop: StopReason::EndTurn,
                cached_input_tokens: None,
            })
        }
    }

    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path().canonicalize().unwrap().join("project");
    fs::create_dir(&cwd).unwrap();
    let cx = ToolContext { cwd: cwd.clone() };
    let delegator = revival_delegator(&cwd, &cwd, json!({"allow":["Agent(fork)", "TaskStop"]}));
    let policy = delegator.fork_policy();
    let tasks = delegator.background.clone();
    let settings = delegator.settings.clone();
    let stop = tasks.stop_tool(settings.permissions.clone(), |_| true);
    let followups = Followups::default();
    let store = Store::new(fixture.path().join("subagents"), "parent");
    *followups.directory.lock().unwrap() = Some(store.clone());
    let mut tools = Vec::new();
    let runner = delegator.attach(&mut tools, Vec::new(), Some(followups.clone()));
    let forks = ConversationForks::new(
        &settings,
        true,
        &mut tools,
        shutdown::Recording::default(),
        &followups,
    );
    let send = tools
        .iter()
        .find(|tool| tool.spec().name == "SendMessage")
        .unwrap();
    let started = Arc::new(tokio::sync::Notify::new());
    let journal = SessionJournal::default();
    let parent = || ConversationFork {
        skill_shell: SkillShellRuntime::default(),
        skill_model: None,
        agent: Agent {
            client: Box::new(WaitingFork(started.clone())),
            fallback: None,
            tools: forks.tools().collect(),
            system: "Fork fixture.".into(),
            system_update: Default::default(),
            file_instructions: None,
            cx: ToolContext { cwd: cwd.clone() },
            additional_directories: Vec::new(),
            max_turns: 2,
            retry: runtime::retry(),
        },
        config: SessionConfig {
            cwd: cwd.clone(),
            provider: "anthropic".into(),
            model: "claude-opus-4-6".into(),
            effort: "medium".into(),
            permissions: "default".into(),
            compaction: false,
            system: "Fork fixture.".into(),
            agent: Some(SessionAgent {
                name: "fork".into(),
                tools: Some(forks.tools().map(|tool| tool.spec().name).collect()),
                disallowed_tools: Vec::new(),
            }),
        },
        history: (Vec::new(), None),
        compaction: None,
        read_state: ReadState::default(),
        memory: None,
        hooks: None,
        usage: journal.usage_recorder(),
        parent_tool_use_id: None,
        planning: false,
        policy: Some(policy),
    };
    let launch = || {
        let output = forks
            .launch(parent(), "Wait for a stop.".into(), &tasks, &followups)
            .unwrap();
        assert!(!output.is_error, "{}", output.content);
        output
            .content
            .lines()
            .find_map(|line| line.strip_prefix("Agent ID: "))
            .unwrap()
            .to_owned()
    };

    let user_stopped = launch();
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    assert_eq!(tasks.stop(&user_stopped).unwrap(), user_stopped);
    assert!(tasks.wait_for_report().await);
    assert!(tasks.notifications()[0].contains("stopped"));
    let automatic = json!({"to":user_stopped,"message":"Resume automatically."});
    let refused = send.run(automatic.clone(), &cx).await;
    assert!(
        refused.is_error && refused.content.contains("The user cancelled this fork"),
        "{}",
        refused.content
    );
    assert!(store.saved_subagent(&user_stopped).unwrap().user_stopped);
    assert!(tasks.running_subagent(&user_stopped).is_none());

    forks.resumes.0.lock().unwrap().clear();
    let refused = send.run(automatic, &cx).await;
    assert!(
        refused.is_error && refused.content.contains("The user cancelled this fork"),
        "{}",
        refused.content
    );
    let opened = runner.follow_subagent(
        &followups,
        &user_stopped,
        "Resume from the transcript.",
        || Ok(parent()),
    );
    assert!(!opened.is_error, "{}", opened.content);
    assert!(tasks.wait_for_report().await);
    let reports = tasks.notifications();
    assert!(
        reports[0].contains("Received Resume from the transcript."),
        "{reports:?}"
    );
    assert!(!store.saved_subagent(&user_stopped).unwrap().user_stopped);
    let accepted = send
        .run(
            json!({"to":user_stopped,"message":"Continue after the user resumed."}),
            &cx,
        )
        .await;
    assert!(!accepted.is_error, "{}", accepted.content);
    assert!(tasks.wait_for_report().await);
    assert!(tasks.notifications()[0].contains("Received Continue after the user resumed."));

    let model_stopped = launch();
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    let stopped = stop.run(json!({"task_id":model_stopped}), &cx).await;
    assert!(!stopped.is_error, "{}", stopped.content);
    assert!(tasks.wait_for_report().await);
    assert!(tasks.notifications()[0].contains("stopped"));
    assert!(!store.saved_subagent(&model_stopped).unwrap().user_stopped);
    let accepted = send
        .run(
            json!({"to":model_stopped,"message":"Resume after TaskStop."}),
            &cx,
        )
        .await;
    assert!(!accepted.is_error, "{}", accepted.content);
    assert!(tasks.wait_for_report().await);
    assert!(tasks.notifications()[0].contains("Received Resume after TaskStop."));
}

#[tokio::test]
async fn saved_subagents_require_a_user_prompt_after_user_stop_and_resume_after_taskstop() {
    struct WaitingSubagent(Arc<tokio::sync::Notify>);

    #[noa_code_core::async_trait]
    impl ModelClient for WaitingSubagent {
        async fn send(
            &self,
            _: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            self.0.notify_one();
            std::future::pending().await
        }
    }

    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path().canonicalize().unwrap().join("project");
    fs::create_dir(&cwd).unwrap();
    let cx = ToolContext { cwd: cwd.clone() };
    let delegator = revival_delegator(
        &cwd,
        &cwd,
        json!({"allow":["Agent(general-purpose)", "TaskStop"]}),
    );
    let policy = delegator.fork_policy();
    let tasks = delegator.background.clone();
    let stop = tasks.stop_tool(delegator.settings.permissions.clone(), |_| true);
    let followups = Followups::default();
    let store = Store::new(fixture.path().join("subagents"), "parent");
    *followups.directory.lock().unwrap() = Some(store.clone());
    let mut tools = Vec::new();
    let runner = delegator.attach(&mut tools, Vec::new(), Some(followups.clone()));
    let send = tools
        .iter()
        .find(|tool| tool.spec().name == "SendMessage")
        .unwrap();
    let model = "claude-opus-4-6";
    let kind = "general-purpose";
    let config = SessionConfig {
        cwd: cwd.clone(),
        provider: "anthropic".into(),
        model: model.into(),
        effort: "medium".into(),
        permissions: "default".into(),
        compaction: false,
        system: "Subagent fixture.".into(),
        agent: Some(SessionAgent {
            name: kind.into(),
            tools: Some(Vec::new()),
            disallowed_tools: Vec::new(),
        }),
    };
    let started = Arc::new(tokio::sync::Notify::new());
    let journal = SessionJournal::default();
    let parent = || ConversationFork {
        skill_shell: SkillShellRuntime::default(),
        skill_model: None,
        agent: Agent {
            client: Box::new(WaitingSubagent(started.clone())),
            fallback: None,
            tools: Vec::new(),
            system: "Parent fixture.".into(),
            system_update: Default::default(),
            file_instructions: None,
            cx: ToolContext { cwd: cwd.clone() },
            additional_directories: Vec::new(),
            max_turns: 1,
            retry: runtime::retry(),
        },
        config: config.clone(),
        history: (Vec::new(), None),
        compaction: None,
        read_state: ReadState::default(),
        memory: None,
        hooks: None,
        usage: journal.usage_recorder(),
        parent_tool_use_id: None,
        planning: false,
        policy: Some(policy),
    };
    let launch = |name: &str| {
        let id = random_session_id().unwrap();
        let mut saved = SavedAgent {
            id: id.clone(),
            name: Some(name.into()),
            teammate: false,
            ancestors: Vec::new(),
            max_turns: 1,
            auto_compact_window: None,
            explicit_effort: None,
            policy,
            worktree: None,
            mcp: None,
            revival: None,
            fork_description: None,
            parent_tool_use_id: None,
            description: Some("Wait for a stop.".into()),
            user_stopped: false,
        };
        let mut journal = store.create(&saved, config.clone()).unwrap();
        let agent = parent().agent;
        let storage = store.clone();
        let background = tasks.clone();
        let spec = background_tasks::Spawn {
            id: id.clone(),
            name: saved.name.clone(),
            agent_type: kind.into(),
            description: "Wait for a stop.".into(),
            ancestors: Vec::new(),
            depth: 1,
            limit: Some(4),
            transcript: Some(store.transcript(&id)),
            skill: None,
        };
        let output = tasks.launch(spec, |job| {
            Box::pin(async move {
                run_saved(
                    &agent,
                    &mut saved,
                    kind,
                    Some("Wait for a stop."),
                    (vec![], None),
                    (&storage, &mut journal),
                    (
                        None,
                        QuietAgent::new(
                            Some(job.interrupt.clone()),
                            Some(job),
                            false,
                            background,
                            None,
                        ),
                        None,
                    ),
                )
                .await
            })
        });
        assert!(!output.is_error, "{}", output.content);
        id
    };
    let has_prompt = |id: &str, expected: &str| {
        noa_code_agent::Session::read(&store.transcript(id))
            .unwrap()
            .messages
            .iter()
            .any(|message| {
                message.role == Role::User && message.blocks.iter().any(|block| {
                matches!(block, Block::Text(text) if text.lines().last() == Some(expected))
            })
            })
    };
    let by_user = launch("user-stopped");
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    tasks.stop(&by_user).unwrap();
    assert!(tasks.wait_for_report().await);
    tasks.notifications();
    assert!(store.saved_subagent(&by_user).unwrap().user_stopped);
    assert_eq!(
        followups.saved_subagent_tasks().unwrap()[0].label,
        "user-stopped"
    );
    let blocked = send
        .run(json!({"to":"user-stopped","message":"Do not resume."}), &cx)
        .await;
    assert!(
        blocked.is_error && blocked.content.contains("The user cancelled this subagent"),
        "{}",
        blocked.content
    );
    assert!(!has_prompt(&by_user, "Do not resume."));
    let manual =
        runner.follow_subagent(&followups, &by_user, "Resume from the transcript.", || {
            Ok(parent())
        });
    assert!(!manual.is_error, "{}", manual.content);
    assert!(tasks.wait_for_report().await);
    tasks.notifications();
    assert!(!store.saved_subagent(&by_user).unwrap().user_stopped);
    assert!(has_prompt(&by_user, "Resume from the transcript."));

    let by_model = launch("model-stopped");
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    let stopped = stop.run(json!({"task_id":by_model}), &cx).await;
    assert!(!stopped.is_error, "{}", stopped.content);
    assert!(tasks.wait_for_report().await);
    tasks.notifications();
    assert!(!store.saved_subagent(&by_model).unwrap().user_stopped);
    let followup = send
        .run(
            json!({"to":"model-stopped","message":"Resume after TaskStop."}),
            &cx,
        )
        .await;
    assert!(
        !followup
            .content
            .contains("The user cancelled this subagent"),
        "{}",
        followup.content
    );
    assert!(has_prompt(&by_model, "Resume after TaskStop."));
}

#[tokio::test]
async fn send_message_resumes_a_finished_conversation_fork_with_its_history_and_memory() {
    struct ForkModel {
        parent_messages: Vec<Message>,
        memory_note: PathBuf,
    }

    #[noa_code_core::async_trait]
    impl ModelClient for ForkModel {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            assert!(request.messages.starts_with(&self.parent_messages));
            assert_eq!(request.system, "Parent system with remembered preferences.");
            assert!(request.tools.iter().any(|tool| tool.name == "write"));
            let (blocks, stop) = match request.messages.last().unwrap().blocks.as_slice() {
                [Block::Text(task)] if task == "Remember the fixture." => (
                    vec![Block::ToolCall {
                        id: "save-note".into(),
                        name: "write".into(),
                        input: json!({"path":self.memory_note,"content":"Remember this fixture.\n"}),
                    }],
                    StopReason::ToolUse,
                ),
                [Block::Text(task)] if task == "Remember the follow-up too." => {
                    assert!(request.messages.iter().any(|message| {
                        matches!(message.blocks.as_slice(), [Block::Text(text)] if text == "Fixture remembered.")
                    }));
                    (
                        vec![Block::ToolCall {
                            id: "save-followup".into(),
                            name: "write".into(),
                            input: json!({"path":self.memory_note,"content":"Follow-up remembered.\n"}),
                        }],
                        StopReason::ToolUse,
                    )
                }
                [
                    Block::ToolResult {
                        call_id,
                        is_error: false,
                        ..
                    },
                ] if call_id == "save-note" => (
                    vec![Block::Text("Fixture remembered.".into())],
                    StopReason::EndTurn,
                ),
                [
                    Block::ToolResult {
                        call_id,
                        is_error: false,
                        ..
                    },
                ] if call_id == "save-followup" => (
                    vec![Block::Text("Follow-up remembered.".into())],
                    StopReason::EndTurn,
                ),
                blocks => panic!("unexpected fork input: {blocks:?}"),
            };
            Ok(Response {
                blocks,
                stop,
                cached_input_tokens: None,
            })
        }
    }

    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path().join("project");
    fs::create_dir(&cwd).unwrap();
    let memory = fixture.path().join("memory");
    let note = memory.join("note.md");
    let state = SessionJournal::default();
    let parent_messages = vec![
        Message {
            role: Role::User,
            blocks: vec![Block::Text("My preference is fixture style.".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("I will use fixture style.".into())],
        },
    ];
    let overrides = json!({
        "env": { "CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS": "1" },
        "permissions": { "allow": ["Agent(fork)"] },
    });
    let settings = settings::Settings::load_with_managed(
        &cwd,
        None,
        noa_code_agent::InstructionSources::default(),
        Some(("fixture".into(), overrides.as_object().unwrap().clone())),
        &fixture.path().join("managed"),
    )
    .unwrap();
    settings
        .permissions
        .set_mode(Some(ClaudePermissionMode::Manual))
        .unwrap();
    let mut tools = noa_code_tools::session_tools_with_file_feedback(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
        settings.permissions.clone(),
        None,
        None,
    )
    .0;
    let followups = Followups::default();
    let forks = ConversationForks::new(
        &settings,
        true,
        &mut tools,
        shutdown::Recording::default(),
        &followups,
    );
    let task = ConversationFork {
        skill_shell: SkillShellRuntime::default(),
        skill_model: None,
        agent: Agent {
            client: Box::new(ForkModel {
                parent_messages: parent_messages.clone(),
                memory_note: note.clone(),
            }),
            fallback: None,
            tools: forks.tools().collect(),
            system: "Parent system with remembered preferences.".into(),
            system_update: Default::default(),
            file_instructions: None,
            cx: ToolContext { cwd: cwd.clone() },
            additional_directories: Vec::new(),
            max_turns: 2,
            retry: runtime::retry(),
        },
        config: SessionConfig {
            cwd: cwd.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            effort: "high".into(),
            permissions: "default".into(),
            compaction: false,
            system: "Parent system".into(),
            agent: None,
        },
        history: (parent_messages.clone(), Some(StopReason::EndTurn)),
        compaction: None,
        read_state: ReadState::default(),
        memory: Some(MemoryDirectory::new(&memory, false).unwrap()),
        hooks: None,
        usage: state.usage_recorder(),
        parent_tool_use_id: None,
        planning: false,
        policy: None,
    };
    let background = background_tasks::Tasks::default();
    let occupant = random_session_id().unwrap();
    let occupied = background.launch(
        background_tasks::Spawn {
            id: occupant.clone(),
            name: None,
            description: "Occupy the only slot".into(),
            agent_type: "general-purpose".into(),
            ancestors: Vec::new(),
            depth: 1,
            limit: Some(1),
            transcript: None,
            skill: None,
        },
        |job| {
            Box::pin(async move {
                job.interrupt.until(std::future::pending::<()>()).await;
                ToolOutput::ok("Slot holder stopped.")
            })
        },
    );
    assert!(!occupied.is_error, "{}", occupied.content);
    let store = Store::new(fixture.path().join("subagents"), "session");
    *followups.directory.lock().unwrap() = Some(store.clone());
    let output = forks
        .launch(
            task,
            "Remember the fixture.".into(),
            &background,
            &followups,
        )
        .unwrap();
    assert!(!output.is_error, "{}", output.content);
    let id = output
        .content
        .lines()
        .find_map(|line| line.strip_prefix("Agent ID: "))
        .unwrap();
    assert!(background.wait_for_report().await);
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        "Remember this fixture.\n"
    );
    let notices = background.notifications();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("Fixture remembered."), "{notices:?}");
    assert!(!notices[0].contains("save-note"), "{notices:?}");
    let saved = noa_code_agent::Session::read(&store.transcript(id)).unwrap();
    assert!(saved.messages.starts_with(&parent_messages));
    assert!(saved.messages.len() > parent_messages.len());
    assert_eq!(saved.config.system, "Parent system");
    let mut delegator = revival_delegator(&cwd, &cwd, json!({"allow":["Agent(fork)"]}));
    delegator.settings = settings;
    delegator.background = background.clone();
    let mut tools = Vec::new();
    delegator.attach(&mut tools, Vec::new(), Some(followups));
    let send = tools
        .iter()
        .find(|tool| tool.spec().name == "SendMessage")
        .unwrap();
    let response = send
        .run(
            json!({"to":id,"message":"Remember the follow-up too."}),
            &ToolContext { cwd },
        )
        .await;
    assert!(!response.is_error, "{}", response.content);
    assert!(background.wait_for_report().await);
    assert_eq!(fs::read_to_string(note).unwrap(), "Follow-up remembered.\n");
    assert!(background.notifications()[0].contains("Follow-up remembered."));
    let resumed = noa_code_agent::Session::read(&store.transcript(id)).unwrap();
    assert!(resumed.messages.starts_with(&saved.messages));
    assert!(resumed.messages.len() > saved.messages.len());
    assert_eq!(resumed.config.system, "Parent system");
    background.stop(&occupant).unwrap();
    background.cancel_and_wait().await;
}
