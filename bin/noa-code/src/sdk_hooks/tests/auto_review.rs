use super::*;

struct NoWorkflowAgents;

impl crate::workflows::runtime::WorkflowAgentExecutor for NoWorkflowAgents {
    fn run_agent(
        &self,
        _spec: crate::workflows::runtime::AgentCallSpec,
        _interrupt: Interrupt,
        _stagger_role: crate::workflows::StaggerRole,
    ) -> Pin<
        Box<
            dyn Future<
                    Output = Result<
                        crate::workflows::runtime::AgentCallOutcome,
                        crate::workflows::runtime::AgentCallError,
                    >,
                > + Send
                + '_,
        >,
    > {
        Box::pin(async {
            Err(crate::workflows::runtime::AgentCallError::Failed(
                "no agents in this fixture".into(),
            ))
        })
    }
}

#[tokio::test]
async fn print_auto_mode_sends_a_workflow_launch_to_the_classifier() {
    for (verdict, launches) in [(CLASSIFIER_ALLOW, true), (CLASSIFIER_DENY, false)] {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path();
        let mut hooks = auto_test_session(cwd, []);
        let reviews = Arc::new(Mutex::new(Vec::new()));
        hooks.session.auto_classifier = Some(Classifier::new(
            Box::new(HookTestClient {
                replies: Mutex::new(VecDeque::from([
                    classifier_context_test_text(verdict),
                    classifier_context_test_text(verdict),
                ])),
                requests: reviews.clone(),
            }),
            "classifier-fixture".into(),
            hooks.session.background.clone(),
            crate::settings::Settings::default().auto_mode_policy(None),
        ));
        let workflow = crate::workflows::runtime::WorkflowTool {
            registry: crate::workflows::runtime::WorkflowRegistry::default(),
            executor: Arc::new(NoWorkflowAgents),
            background: hooks.session.background.clone(),
            rules: hooks.session.rules.clone(),
            approve: |_| false,
            user_config: None,
            plugins: Vec::new(),
            project_trusted: false,
            consents: None,
            interactive: false,
            can_read_files: false,
            storage_dir: None,
            max_concurrent: 1,
            prefix_stagger: Duration::ZERO,
            size_guideline: crate::workflows::SizeGuideline::Medium,
            size_guideline_explicit: false,
            ultracode: false,
            default_model: "claude-sonnet-5-5".into(),
            default_effort: "medium".into(),
        };
        let requests = Arc::default();
        let mut agent = classifier_context_test_agent(
            cwd,
            &hooks,
            [
                classifier_context_test_call(
                    "wf",
                    "Workflow",
                    json!({"script":"export const meta = { name: 'probe', description: 'probe' }\nreturn 1"}),
                ),
                classifier_context_test_text("Done."),
            ],
            &requests,
        );
        agent.tools = vec![Box::new(workflow)];
        let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
        terminal.tool_hooks = Some(hooks.clone());
        let outcome = with_tool_hooks(Some(hooks), agent.run("Run the probe.", &mut terminal))
            .await
            .unwrap();
        assert_eq!(outcome.final_text, "Done.");
        let requests = requests.lock().unwrap();
        let result = match requests[1].last().unwrap().blocks.as_slice() {
            [
                Block::ToolResult {
                    call_id,
                    content,
                    is_error,
                    ..
                },
            ] if call_id == "wf" => (content.clone(), *is_error),
            other => panic!("unexpected tool result {other:?}"),
        };
        assert_eq!(!result.1, launches, "{verdict}: {}", result.0);
        if launches {
            assert!(result.0.contains("async_launched"), "{}", result.0);
        }
        assert!(!reviews.lock().unwrap().is_empty(), "{verdict}");
    }
}

fn classifier_test_delegator(cwd: &Path, hooks: &ToolHooks) -> crate::agent_profiles::Delegator {
    let rules = hooks.session.rules.clone();
    let mut settings = crate::settings::Settings::default();
    settings.permissions = rules.clone();
    settings.directories = hooks.directories.clone();
    let compaction = crate::model_controls::Controls::new(&settings, None, None, None).compaction;
    let mut profile = noa_code_tools::AgentDefinition::builtin("general-purpose").unwrap();
    profile.permission_mode = Some("dontAsk".into());
    crate::agent_profiles::Delegator {
        mcp: None,
        catalog: Arc::new(crate::agent_profiles::Catalog::new(
            cwd.into(),
            None,
            false,
            [("reviewer".into(), profile)].into(),
            false,
            false,
            rules,
        )),
        backend: crate::providers::Backend::Anthropic,
        api: crate::providers::Api::new("fixture".into(), "http://127.0.0.1:1".into()),
        model: Arc::new(std::sync::RwLock::new((
            "claude-sonnet-4-6".into(),
            "medium".into(),
        ))),
        settings,
        compaction,
        thinking: Default::default(),
        approve: |_| false,
        system_update: Arc::default(),
        primary_instructions: String::new(),
        file_instructions: None,
        max_turns: 1,
        permissions: PermissionMode::WorkspaceWrite,
        protected: Default::default(),
        verification: None,
        context_files: noa_code_tools::ContextFiles::new(cwd, &[], ".claude/skills"),
        language_servers: Default::default(),
        appendix: String::new(),
        interactive: false,
        live_background: false,
        background_worker: false,
        selection: crate::tool_selection::Selection::defaults(),
        cwd: cwd.into(),
        background: hooks.session.background.clone(),
        shutdown: None,
        shell_background: None,
        monitor_timeout_ms: None,
    }
}

#[tokio::test]
async fn auto_mode_blocks_a_send_message_before_delivery() {
    assert_message_review_before_delivery(ClaudePermissionMode::Auto, false).await;
}

#[tokio::test]
async fn plan_mode_blocks_a_send_message_before_delivery() {
    assert_message_review_before_delivery(ClaudePermissionMode::Plan, false).await;
}

#[tokio::test]
async fn auto_mode_blocks_a_teammate_shutdown_request_before_delivery() {
    assert_message_review_before_delivery(ClaudePermissionMode::Auto, true).await;
}

async fn assert_message_review_before_delivery(mode: ClaudePermissionMode, teammate: bool) {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let mut hooks = auto_test_session(cwd, []);
    hooks.session.rules.configure_plan_shell(true, false);
    hooks
        .session
        .permissions
        .restore_session(Some(mode), None)
        .unwrap();
    let reviews = Arc::new(Mutex::new(Vec::new()));
    let background = hooks.session.background.clone();
    hooks.session.auto_classifier = Some(Classifier::new(
        Box::new(HookTestClient {
            replies: Mutex::new(VecDeque::from([
                classifier_context_test_text(CLASSIFIER_DENY),
                classifier_context_test_text(CLASSIFIER_ALLOW),
            ])),
            requests: reviews.clone(),
        }),
        "classifier-fixture".into(),
        background.clone(),
        crate::settings::Settings::default().auto_mode_policy(None),
    ));
    let (hold, wait) = tokio::sync::oneshot::channel();
    let spawn = crate::background_tasks::Spawn {
        id: "11111111-1111-4111-8111-111111111111".into(),
        description: "Inspect a fixture".into(),
        name: Some("reviewer".into()),
        agent_type: "general-purpose".into(),
        ancestors: Vec::new(),
        depth: 1,
        limit: Some(1),
        transcript: None,
        skill: None,
    };
    let work = |_| {
        Box::pin(async move {
            wait.await.unwrap();
            ToolOutput::ok("Done.")
        }) as noa_code_agent::Delegation
    };
    let output = if teammate {
        background.launch_teammate(spawn, None, work)
    } else {
        background.launch(spawn, work)
    };
    assert!(!output.is_error);
    let requests = Arc::default();
    let (denied, allowed, expected) = if teammate {
        (
            json!({"to":"reviewer","message":{"type":"shutdown_request","reason":"First attempt"}}),
            json!({"to":"11111111-1111-4111-8111-111111111111","message":{"type":"shutdown_request","reason":"Second attempt"}}),
            "<reason>Second attempt</reason>",
        )
    } else {
        (
            json!({"to":"reviewer","message":"Use the first fixture.","summary":"First fixture"}),
            json!({"to":"11111111-1111-4111-8111-111111111111","message":"Use the second fixture."}),
            "<message>Use the second fixture.</message>",
        )
    };
    let mut agent = classifier_context_test_agent(
        cwd,
        &hooks,
        [
            classifier_context_test_call("denied", "SendMessage", denied.clone()),
            classifier_context_test_call("allowed", "SendMessage", allowed.clone()),
            classifier_context_test_text("Done."),
        ],
        &requests,
    );
    let mut delegator = classifier_test_delegator(cwd, &hooks);
    if teammate {
        let settings = json!({"env":{
            "CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS":"1",
            "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS":"0"
        }});
        let mut settings = crate::settings::Settings::load_with_managed(
            cwd,
            None,
            noa_code_agent::InstructionSources::ALL,
            Some(("--settings".into(), settings.as_object().unwrap().clone())),
            &cwd.join("managed"),
        )
        .unwrap();
        settings.permissions = delegator.settings.permissions.clone();
        settings.directories = delegator.settings.directories.clone();
        delegator.settings = settings;
        delegator.interactive = true;
        delegator.live_background = true;
    }
    delegator.attach(
        &mut agent.tools,
        Vec::new(),
        Some(crate::agent_profiles::Followups::default()),
    );
    let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
    terminal.tool_hooks = Some(hooks.clone());
    let outcome = with_tool_hooks(
        Some(hooks),
        agent.run(
            "Send the approved directions to the reviewer.",
            &mut terminal,
        ),
    )
    .await
    .unwrap();
    assert_eq!(outcome.final_text, "Done.");
    let job = background.matching("reviewer", &[]).remove(0);
    let messages = job.take_messages(false);
    hold.send(()).unwrap();
    assert_eq!(
        messages.len(),
        1,
        "only the approved message may be delivered"
    );
    assert!(messages[0].contains(expected));
    let requests = requests.lock().unwrap();
    assert!(matches!(requests[1].last().unwrap().blocks.as_slice(),
        [Block::ToolResult { call_id, content, is_error: true, .. }]
        if call_id == "denied" && content.contains("Fixture requires review")
    ));
    let reviews = reviews.lock().unwrap();
    assert_eq!(reviews.len(), 2);
    let input = |index: usize| {
        serde_json::from_str::<Value>(&noa_code_agent::response_text(&reviews[index][0].blocks))
            .unwrap()
    };
    assert_eq!(input(0)["tool"], "SendMessage");
    assert_eq!(input(0)["tool_input"], denied);
    assert_eq!(input(1)["tool_input"], allowed);
}

#[tokio::test]
async fn plan_mode_reviews_shell_commands_before_execution() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let hooks = auto_test_session(
        workspace.path(),
        [
            (CLASSIFIER_DENY, StopReason::EndTurn),
            (CLASSIFIER_ALLOW, StopReason::EndTurn),
            (CLASSIFIER_ALLOW, StopReason::EndTurn),
        ],
    );
    hooks.session.rules.configure_plan_shell(true, false);
    hooks
        .session
        .permissions
        .restore_session(Some(ClaudePermissionMode::Plan), None)
        .unwrap();
    let denied = run_auto_test_shell(&hooks, "denied", "printf denied").await;
    assert!(
        denied.content.contains("Fixture requires review"),
        "{}",
        denied.content
    );
    let allowed = run_auto_test_shell(&hooks, "allowed", "printf approved").await;
    assert_eq!(allowed.content, "exit: 0\napproved");
    let write = run_auto_test_shell(&hooks, "write", "printf unexpected > fixture.txt").await;
    assert!(write.is_error);
    assert!(!workspace.path().join("fixture.txt").exists());
}

#[tokio::test]
async fn plan_approval_starts_auto_review_in_the_current_turn() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut hooks = auto_test_session(workspace.path(), [(CLASSIFIER_DENY, StopReason::EndTurn)]);
    hooks.session.permissions = hooks
        .session
        .permissions
        .with_plan_file(Arc::new(noa_code_tools::PlanFile::default()), false);
    hooks
        .session
        .permissions
        .restore_session(
            Some(ClaudePermissionMode::Plan),
            Some("Inspect the fixture."),
        )
        .unwrap();
    assert!(!hooks.session.rules.reviews_plan_shell());
    hooks.session.auto_classifier = hooks
        .session
        .auto_classifier
        .take()
        .filter(|_| hooks.session.permissions.needs_auto_classifier(false));
    let waiting = run_auto_test_shell(&hooks, "waiting", "printf awaiting-approval").await;
    assert!(waiting.is_error);
    assert_eq!(
        waiting.content,
        "permission required by Claude Code settings"
    );
    hooks
        .session
        .permissions
        .set(ClaudePermissionMode::Auto)
        .unwrap();
    let output = run_auto_test_shell(&hooks, "denied", "printf denied").await;
    assert!(output.is_error);
    assert!(
        output.content.contains("Fixture requires review"),
        "{}",
        output.content
    );
}

#[tokio::test]
async fn auto_mode_reviews_agent_before_launch_even_with_a_blanket_allow_rule() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let mut hooks = configured_tool_hooks(
        cwd,
        json!({
            "permissions":{"allow":["Agent"]},
            "hooks":{
                "PermissionDenied":[{"matcher":"Agent","hooks":[{"type":"command","command":"true"}]}],
                "WorktreeCreate":[{"hooks":[{"type":"command","command":"printf 'launch\\n' >> launches.log; exit 2"}]}]
            }
        }),
    );
    hooks.session.print = true;
    hooks
        .session
        .permissions
        .restore_session(Some(ClaudePermissionMode::Auto), None)
        .unwrap();
    let classifier_requests = Arc::new(Mutex::new(Vec::new()));
    hooks.session.auto_classifier = Some(Classifier::new(
        Box::new(HookTestClient {
            replies: Mutex::new(VecDeque::from([
                classifier_context_test_text(CLASSIFIER_DENY),
                classifier_context_test_text(CLASSIFIER_ALLOW),
            ])),
            requests: classifier_requests.clone(),
        }),
        "classifier-fixture".into(),
        hooks.session.background.clone(),
        crate::settings::Settings::default().auto_mode_policy(None),
    ));
    let delegator = classifier_test_delegator(cwd, &hooks);
    let main_requests = Arc::default();
    let call = |id: &str, prompt: &str| {
        classifier_context_test_call(
            id,
            "Agent",
            json!({
                "subagent_type":"reviewer", "description":"Inspect a fixture", "prompt":prompt,
                "isolation":"worktree"
            }),
        )
    };
    let mut agent = classifier_context_test_agent(
        cwd,
        &hooks,
        [
            call("denied", "Read the first fixture."),
            call("allowed", "Read the second fixture."),
            classifier_context_test_text("Done."),
        ],
        &main_requests,
    );
    delegator.attach(&mut agent.tools, Vec::new(), None);
    let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
    terminal.tool_hooks = Some(hooks.clone());
    let outcome = with_tool_hooks(
        Some(hooks),
        agent.run("Inspect the approved fixture.", &mut terminal),
    )
    .await
    .unwrap();
    assert_eq!(outcome.final_text, "Done.");
    let main_requests = main_requests.lock().unwrap();
    assert!(matches!(main_requests[1].last().unwrap().blocks.as_slice(),
        [Block::ToolResult { call_id, content, is_error: true, .. }]
        if call_id == "denied" && content.contains("Fixture requires review")
    ));
    assert_eq!(
        std::fs::read_to_string(cwd.join("launches.log")).unwrap(),
        "launch\n"
    );
    let reviews = classifier_requests.lock().unwrap();
    assert_eq!(reviews.len(), 2);
    let input: Value =
        serde_json::from_str(&noa_code_agent::response_text(&reviews[0][0].blocks)).unwrap();
    assert_eq!(input["tool"], "Agent");
    assert_eq!(input["tool_input"]["prompt"], "Read the first fixture.");
    assert_eq!(input["tool_input"]["isolation"], "worktree");
}
