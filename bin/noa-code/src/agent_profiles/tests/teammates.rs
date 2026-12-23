use super::*;

struct IdleHookModel;

#[noa_code_core::async_trait]
impl ModelClient for IdleHookModel {
    async fn send(
        &self,
        request: &Request<'_>,
        _: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError> {
        let report = match request.messages.last().unwrap().blocks.as_slice() {
            [Block::Text(task)] if task.ends_with("Review the fixture.") => "Initial report",
            [Block::ModelContext(reason)] if reason.contains("Check the artifact.") => {
                "Artifact checked"
            }
            [Block::ModelContext(reason)] if reason.contains("Verify the result.") => {
                "Result verified"
            }
            blocks => panic!("unexpected idle-hook input: {blocks:?}"),
        };
        Ok(Response {
            blocks: vec![Block::Text(report.into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        })
    }
}

async fn run_teammate_idle_hook_fixture(cwd: &Path, commands: Value) -> String {
    let mut directories = settings::DirectorySettings::default();
    let settings = json!({"hooks":{"TeammateIdle":[{
        "matcher":"^never-matches$","hooks":commands
    }]}});
    directories.configure_hooks(settings.as_object().unwrap(), true, cwd);
    let tasks = background_tasks::Tasks::default();
    let rules = Arc::new(PermissionRules::default());
    let root_hooks = sdk_hooks::Hooks::default().tool_interceptor(false, &directories, || {
        sdk_hooks::ToolSession {
            host: None,
            session_id: "12345678-1234-4321-8765-123456789012".into(),
            transcript_path: cwd.join("lead.jsonl"),
            cwd: cwd.into(),
            permissions: crate::permission_controls::Controls::new(
                rules.clone(),
                PermissionMode::Full,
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
            approve: |_| false,
            print: false,
            approval_terminal: false,
            mcp: Default::default(),
            agent_type: None,
            background: tasks.clone(),
            stop_hook_cap: 8,
            auto_classifier: None,
            auto_fallback: Default::default(),
            auto_compaction: false,
            compaction_disabled: false,
        }
    });
    let transcript = cwd.join("researcher.jsonl");
    let spawn = background_tasks::Spawn {
        id: "11111111-1111-4111-8111-111111111111".into(),
        description: "Review the fixture".into(),
        name: Some("researcher".into()),
        agent_type: "reviewer".into(),
        ancestors: Vec::new(),
        depth: 1,
        limit: Some(1),
        transcript: Some(transcript.clone()),
        skill: None,
    };
    let child_tasks = tasks.clone();
    let cwd = cwd.to_owned();
    let launched = tasks.launch_teammate(spawn, None, |job| {
        Box::pin(async move {
            let config = SessionConfig {
                cwd: cwd.clone(),
                provider: "anthropic".into(),
                model: "fixture".into(),
                effort: "medium".into(),
                permissions: "default".into(),
                compaction: false,
                system: String::new(),
                agent: None,
            };
            let mut journal = noa_code_agent::Session::create(&transcript, config)
                .unwrap()
                .into_journal();
            let agent = Agent {
                client: Box::new(IdleHookModel),
                fallback: None,
                tools: Vec::new(),
                system: String::new(),
                system_update: Default::default(),
                file_instructions: None,
                cx: ToolContext { cwd },
                additional_directories: Vec::new(),
                max_turns: 4,
                retry: runtime::retry(),
            };
            let observer = QuietAgent::new(
                Some(job.interrupt.clone()),
                Some(job),
                false,
                child_tasks,
                None,
            );
            let outcome = sdk_hooks::with_tool_hooks(
                root_hooks,
                run_child(
                    &agent,
                    "Review the fixture.",
                    (None, "reviewer"),
                    (Vec::new(), None),
                    observer,
                    Some(&mut journal),
                ),
            )
            .await
            .unwrap();
            report("reviewer", "", &outcome)
        })
    });
    assert!(!launched.is_error, "{}", launched.content);
    let notification =
        tokio::time::timeout(std::time::Duration::from_secs(5), tasks.wait_for_report())
            .await
            .unwrap();
    assert!(notification);
    let message = tasks.notifications().join("\n");
    assert!(message.contains("Teammate researcher is idle"), "{message}");
    assert!(tasks.has_running_tasks());
    tasks.stop("researcher").unwrap();
    tasks.cancel_and_wait().await;
    message
}

#[tokio::test]
async fn teammate_idle_retries_with_exit_two_and_json_feedback_before_notifying_the_lead() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let command = r#"cat >> idle.jsonl
if [ ! -f first ]; then
    touch first
    printf 'Check the artifact.' >&2
    exit 2
fi
if [ ! -f second ]; then
    touch second
    printf '%s' '{"decision":"block","reason":"Verify the result."}'
fi"#;
    let message =
        run_teammate_idle_hook_fixture(cwd, json!([{"type":"command","command":command}])).await;
    assert!(message.contains("Result verified"), "{message}");
    let input = fs::read_to_string(cwd.join("idle.jsonl")).unwrap();
    let events: Vec<Value> = input
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 3);
    let event = &events[0];
    assert_eq!(event["hook_event_name"], "TeammateIdle");
    assert_eq!(event["teammate_name"], "researcher");
    assert_eq!(event["team_name"], "session-12345678");
    assert_eq!(event["agent_id"], "11111111-1111-4111-8111-111111111111");
    assert_eq!(event["cwd"], cwd.to_str().unwrap());
    assert_eq!(
        event["transcript_path"],
        cwd.join("researcher.jsonl").to_str().unwrap()
    );
    assert_eq!(event["permission_mode"], "default");
}

#[tokio::test]
async fn teammate_idle_continue_false_overrides_blocks_and_records_its_reason() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let message = run_teammate_idle_hook_fixture(
        cwd,
        json!([
            {"type":"command","command":"printf 'Check the artifact.' >&2; exit 2"},
            {"type":"command","command":r#"printf '%s' '{"continue":false,"stopReason":"Wait for a manual check."}'"#}
        ]),
    ).await;
    assert!(message.contains("Initial report"), "{message}");
    let saved = noa_code_agent::Session::read(&cwd.join("researcher.jsonl")).unwrap();
    assert_eq!(saved.stop, Some(StopReason::EndTurn));
    assert!(matches!(
        &saved.messages.last().unwrap().blocks[..],
        [Block::ModelContext(reason)] if reason.contains("Wait for a manual check.")
    ));
    assert_eq!(saved.messages.len(), 3);
}

#[derive(Default)]
struct PlanningTeammateModel(Mutex<usize>);

#[noa_code_core::async_trait]
impl ModelClient for PlanningTeammateModel {
    async fn send(
        &self,
        request: &Request<'_>,
        _: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError> {
        let mut index = self.0.lock().unwrap();
        let current = *index;
        *index += 1;
        let has_tool = |name| request.tools.iter().any(|tool| tool.name == name);
        assert_eq!(has_tool("write"), current >= 5, "request {current}");
        assert_eq!(has_tool("ExitPlanMode"), current < 5, "request {current}");
        let last = request.messages.last().unwrap();
        let calls = |name: &str, input| Response {
            blocks: vec![Block::ToolCall {
                id: format!("fixture-{current}"),
                name: name.into(),
                input,
            }],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        };
        let answer = |text: &str| Response {
            blocks: vec![Block::Text(text.into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        };
        Ok(match current {
            0 => calls(
                "write",
                json!({"path":"result.txt","content":"not approved"}),
            ),
            1 => {
                assert!(matches!(
                    &last.blocks[..],
                    [Block::ToolResult { is_error: true, .. }]
                ));
                calls("ExitPlanMode", json!({"plan":"# First <draft>"}))
            }
            2 | 4 => answer("Waiting for review."),
            3 => {
                assert!(
                    matches!(&last.blocks[..], [Block::ModelContext(feedback)] if feedback.contains("requested revisions") && feedback.contains("Add verification"))
                );
                calls(
                    "ExitPlanMode",
                    json!({"plan":"# Revised plan\nVerify the output."}),
                )
            }
            5 => {
                assert!(
                    matches!(&last.blocks[..], [Block::ModelContext(feedback)] if feedback.contains("approved") && feedback.contains("Verify the output."))
                );
                calls("write", json!({"path":"result.txt","content":"approved"}))
            }
            6 => {
                assert!(
                    matches!(
                        &last.blocks[..],
                        [Block::ToolResult {
                            is_error: false,
                            ..
                        }]
                    ),
                    "{last:?}"
                );
                answer("Implemented the approved plan.")
            }
            _ => panic!("unexpected request {current}"),
        })
    }
}

#[tokio::test]
async fn a_teammate_revises_a_rejected_plan_and_can_write_only_after_lead_approval() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let tasks = background_tasks::Tasks::default();
    let mut rules = PermissionRules::default();
    rules
        .add_settings(
            cwd,
            cwd,
            false,
            json!({"permissions":{
                "allow":["Write"]
            }})
            .as_object()
            .unwrap(),
        )
        .unwrap();
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    let rules = Arc::new(rules);
    let child_rules = rules.clone();
    let spawn = background_tasks::Spawn {
        id: random_session_id().unwrap(),
        description: "Plan implementation".into(),
        name: Some("researcher".into()),
        agent_type: "reviewer".into(),
        ancestors: Vec::new(),
        depth: 1,
        limit: Some(1),
        transcript: None,
        skill: None,
    };
    let child_tasks = tasks.clone();
    let child_cwd = cwd.to_owned();
    let launched = tasks.launch_teammate(spawn, None, |job| {
        Box::pin(async move {
            assert_eq!(
                job.cycle_teammate_permission_mode().unwrap(),
                ClaudePermissionMode::AcceptEdits
            );
            assert_eq!(
                job.cycle_teammate_permission_mode().unwrap(),
                ClaudePermissionMode::Plan
            );
            let mut tools: Vec<Box<dyn Tool>> = noa_code_tools::default_tools_with_permissions(
                PermissionMode::WorkspaceWrite,
                |_| false,
                ProtectedPaths::default(),
                child_rules.clone(),
            )
            .into_iter()
            .map(|tool| {
                Box::new(teammate_tool(SharedTool::from(tool), &child_rules)) as Box<dyn Tool>
            })
            .collect();
            tools.push(Box::new(TeammatePlanTool {
                job: job.clone(),
                tasks: child_tasks.clone(),
                rules: child_rules.clone(),
                can_send: true,
            }));
            let agent = Agent {
                client: Box::<PlanningTeammateModel>::default(),
                fallback: None,
                tools,
                system: String::new(),
                system_update: Default::default(),
                file_instructions: None,
                cx: ToolContext { cwd: child_cwd },
                additional_directories: Vec::new(),
                max_turns: 4,
                retry: runtime::retry(),
            };
            let observer = QuietAgent::new(
                Some(job.interrupt.clone()),
                Some(job.clone()),
                false,
                child_tasks,
                None,
            );
            let outcome = child_rules
                .with_teammate_mode(
                    move |lead| Some(job.teammate_permission_mode(lead)),
                    run_child(
                        &agent,
                        "Plan the implementation.",
                        (None, "reviewer"),
                        (vec![], None),
                        observer,
                        None,
                    ),
                )
                .await
                .unwrap();
            report("reviewer", "", &outcome)
        })
    });
    assert!(!launched.is_error, "{}", launched.content);

    async fn pending_review(tasks: &background_tasks::Tasks) -> (String, String) {
        loop {
            assert!(tasks.wait_for_report().await);
            for notice in tasks.notifications() {
                if let Some(details) = notice.strip_prefix("<plan-approval-request request_id=\"") {
                    return (details.split_once('"').unwrap().0.to_owned(), notice);
                }
            }
        }
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let (first, notice) = pending_review(&tasks).await;
        assert!(notice.contains("# First &lt;draft&gt;"));
        assert!(!cwd.join("result.txt").exists());
        assert!(
            tasks
                .respond_to_teammate_plan("researcher", "another-id", true, None)
                .is_error
        );
        assert!(
            !tasks
                .respond_to_teammate_plan("researcher", &first, false, Some("Add verification"))
                .is_error
        );
        let (second, notice) = pending_review(&tasks).await;
        assert_ne!(first, second);
        assert!(notice.contains("Verify the output."));
        assert!(!cwd.join("result.txt").exists());
        assert!(
            tasks
                .respond_to_teammate_plan("researcher", &first, true, None)
                .is_error
        );
        assert!(
            !tasks
                .respond_to_teammate_plan("researcher", &second, true, None)
                .is_error
        );
        loop {
            assert!(tasks.wait_for_report().await);
            if tasks
                .notifications()
                .iter()
                .any(|notice| notice.contains("Implemented the approved plan."))
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        fs::read_to_string(cwd.join("result.txt")).unwrap(),
        "approved"
    );
    assert_eq!(rules.active_mode(), Some(ClaudePermissionMode::Manual));
    tasks.cancel_and_wait().await;
}
