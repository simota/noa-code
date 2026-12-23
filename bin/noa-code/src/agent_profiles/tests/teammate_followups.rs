use super::*;

#[tokio::test]
async fn named_teammate_keeps_its_conversation_open_and_accepts_followups_after_idle() {
    named_teammate_followup(None).await;
}

#[tokio::test]
async fn a_user_prompt_to_an_idle_teammate_opens_a_turn_in_the_same_conversation() {
    named_teammate_followup(Some("Revise the task.")).await;
}

async fn named_teammate_followup(user_prompt: Option<&'static str>) {
    let workspace = noa_code_tools::tempdir().unwrap();
    let tasks = background_tasks::Tasks::default();
    let id = random_session_id().unwrap();
    let started = Arc::new(Notify::new());
    let reply = Arc::new(Notify::new());
    let model = ChildModel {
        started: started.clone(),
        reply: reply.clone(),
        expected_followup: user_prompt.unwrap_or(AGENT_FOLLOWUP),
    };
    let spawn = background_tasks::Spawn {
        id: id.clone(),
        description: "Original task".into(),
        name: Some("researcher".into()),
        agent_type: "reviewer".into(),
        ancestors: Vec::new(),
        depth: 1,
        limit: Some(1),
        transcript: None,
        skill: None,
    };
    let child_tasks = tasks.clone();
    let cwd = workspace.path().to_owned();
    let launched = tasks.launch_teammate(spawn, None, |job| {
        Box::pin(async move {
            let agent = Agent {
                client: Box::new(model),
                fallback: None,
                tools: Vec::new(),
                system: String::new(),
                system_update: Default::default(),
                file_instructions: None,
                cx: ToolContext { cwd },
                additional_directories: Vec::new(),
                max_turns: 1,
                retry: runtime::retry(),
            };
            let observer = QuietAgent::new(
                Some(job.interrupt.clone()),
                Some(job),
                false,
                child_tasks,
                None,
            );
            let outcome = run_child(
                &agent,
                "Start the original task.",
                (None, "reviewer"),
                (Vec::new(), None),
                observer,
                None,
            )
            .await
            .unwrap();
            report("reviewer", "", &outcome)
        })
    });
    assert!(!launched.is_error, "{}", launched.content);
    started.notified().await;
    reply.notify_one();
    assert!(tasks.wait_for_report().await);
    assert!(tasks.notifications()[0].contains("Initial report"));
    let [job]: [background_tasks::Job; 1] = tasks.matching(&id, &[]).try_into().ok().unwrap();
    assert!(
        tasks
            .command(background_tasks::Command::List)
            .contains("idle")
    );
    if let Some(text) = user_prompt {
        job.send_user_prompt(text, vec![Block::Text(text.into())])
            .unwrap();
    } else {
        assert!(!job.deliver("Revise the task.").await.unwrap().is_error);
    }
    assert!(tasks.wait_for_report().await);
    assert!(tasks.notifications()[0].contains("Revised report"));
    tasks.stop("researcher").unwrap();
    tasks.cancel_and_wait().await;
    assert!(!tasks.has_running_tasks());
}

struct MonitorModel {
    idle: Arc<Notify>,
}

impl ModelClient for MonitorModel {
    fn send<'a, 'b, 'c, 'd, 'future>(
        &'a self,
        request: &'b Request<'c>,
        _: &'d mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Pin<Box<dyn Future<Output = Result<Response, ModelError>> + Send + 'future>>
    where
        'a: 'future,
        'b: 'future,
        'c: 'future,
        'd: 'future,
    {
        let has_context =
            |fragment: &str| {
                request.messages.iter().flat_map(|message| &message.blocks).any(
                |block| matches!(block, Block::ModelContext(text) if text.contains(fragment)),
            )
            };
        let (blocks, stop) = if request.messages.len() == 1 {
            assert!(request.tools.iter().any(|tool| tool.name == "Monitor"));
            (
                vec![Block::ToolCall {
                    id: "watch".into(),
                    name: "Monitor".into(),
                    input: serde_json::json!({
                        "command": "while [ ! -f release ]; do sleep .02; done; printf 'child event\\n'",
                        "description": "Read child output",
                        "timeout_ms": 5_000,
                    }),
                }],
                StopReason::ToolUse,
            )
        } else if has_context("Monitor command exited.") {
            assert!(has_context("<event>child event</event>"));
            (
                vec![Block::Text("Child saw the event and exit.".into())],
                StopReason::EndTurn,
            )
        } else {
            self.idle.notify_one();
            (
                vec![Block::Text("Waiting for the monitor.".into())],
                StopReason::EndTurn,
            )
        };
        Box::pin(std::future::ready(Ok(Response {
            blocks,
            stop,
            cached_input_tokens: None,
        })))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_monitor_continues_the_childs_history_after_an_end_turn() {
    let directory = std::env::temp_dir().join(random_session_id().unwrap());
    std::fs::create_dir(&directory).unwrap();
    let tasks = background_tasks::Tasks::default();
    let idle = Arc::new(Notify::new());
    let allow = |_: noa_code_tools::ApprovalRequest<'_>| true;
    let agent = Agent {
        client: Box::new(MonitorModel { idle: idle.clone() }),
        fallback: None,
        tools: vec![Box::new(shell_mode::Monitor {
            bash: noa_code_tools::Bash::new(PermissionMode::Full, allow, ProtectedPaths::default()),
            tasks: tasks.clone(),
            max_ms: 600_000,
            proxy: Default::default(),
            policy: Default::default(),
        })],
        system: String::new(),
        system_update: Default::default(),
        file_instructions: None,
        cx: ToolContext {
            cwd: directory.canonicalize().unwrap(),
        },
        additional_directories: Vec::new(),
        max_turns: 2,
        retry: runtime::retry(),
    };
    let work = run_child(
        &agent,
        "Watch the fixture.",
        (None, "watcher"),
        (Vec::new(), None),
        QuietAgent::new(None, None, false, tasks.clone(), None),
        None,
    );
    let release = async {
        idle.notified().await;
        std::fs::write(directory.join("release"), "").unwrap();
    };
    let (outcome, ()) = tokio::time::timeout(std::time::Duration::from_secs(6), async {
        tokio::join!(Box::pin(work), release)
    })
    .await
    .unwrap();
    let outcome = outcome.unwrap();
    assert_eq!(outcome.final_text, "Child saw the event and exit.");
    assert!(tasks.take_monitor_context().is_empty());
    let events = tasks.events();
    let [
        background_tasks::Event::Started(started),
        background_tasks::Event::Finished { sdk },
    ] = events.as_slice()
    else {
        panic!("expected the child monitor to start and finish");
    };
    assert!(started["parent_task_id"].is_string());
    assert_eq!(sdk["status"], "completed");
    std::fs::remove_file(started["output_file"].as_str().unwrap()).unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}
