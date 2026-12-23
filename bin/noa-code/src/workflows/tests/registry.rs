use super::*;

#[tokio::test]
async fn workflow_registry_runs_replays_and_renders_progress() {
    let registry = runtime::WorkflowRegistry::default();
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let executor = Arc::new(MockWorkflowExecutor {
        calls: calls.clone(),
        ..MockWorkflowExecutor::default()
    });
    let script = r#"
export const meta = { name: 'demo', description: 'demo workflow', phases: ['One', 'Two'] }
phase('One')
log('step one')
const a = await agent('first', { label: 'a' })
phase('Two')
const b = await agent('second', { label: 'b' })
return { a, b }
"#;
    let launched = registry
        .start_run(
            runtime::LaunchOptions {
                script: script.into(),
                script_path: None,
                args: None,
                resume_from_run_id: None,
                max_concurrent: 4,
                prefix_stagger: Duration::ZERO,
                size_guideline: SizeGuideline::Small,
                size_guideline_explicit: true,
                ultracode: false,
                storage_dir: None,
                cwd: std::env::temp_dir(),
                default_model: "claude-sonnet-5-5".into(),
                default_effort: "medium".into(),
            },
            executor.clone(),
            None,
        )
        .unwrap();

    for _ in 0..80 {
        if registry
            .get(&launched.run_id)
            .is_some_and(|snap| snap.status == runtime::RunStatus::Completed)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let first_snap = registry.get(&launched.run_id).unwrap();
    assert_eq!(first_snap.status, runtime::RunStatus::Completed);
    assert_eq!(
        first_snap.result,
        Some(json!({ "a": "done:first", "b": "done:second" }))
    );
    assert_eq!(calls.lock().unwrap().len(), 2);

    let single_view = registry.render_command(
        runtime::Command::List,
        &std::env::temp_dir(),
        (None, &[], true),
        false,
    );
    assert!(
        single_view.contains("Workflow wf-1 · demo [completed]"),
        "{single_view}"
    );
    assert!(single_view.contains("step one"), "{single_view}");

    let edited_script = script.replace("'second'", "'second-edited'");
    let resumed = registry
        .start_run(
            runtime::LaunchOptions {
                script: edited_script,
                script_path: None,
                args: None,
                resume_from_run_id: Some(launched.run_id.clone()),
                max_concurrent: 4,
                prefix_stagger: Duration::ZERO,
                size_guideline: SizeGuideline::Medium,
                size_guideline_explicit: false,
                ultracode: false,
                storage_dir: None,
                cwd: std::env::temp_dir(),
                default_model: "claude-sonnet-5-5".into(),
                default_effort: "medium".into(),
            },
            executor.clone(),
            None,
        )
        .unwrap();

    for _ in 0..80 {
        if registry
            .get(&resumed.run_id)
            .is_some_and(|snap| snap.status == runtime::RunStatus::Completed)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let second_snap = registry.get(&resumed.run_id).unwrap();
    assert_eq!(second_snap.status, runtime::RunStatus::Completed);
    assert_eq!(
        second_snap.result,
        Some(json!({ "a": "done:first", "b": "done:second-edited" }))
    );
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        &["first", "second", "second-edited"]
    );

    let missing = registry
        .start_run(
            runtime::LaunchOptions {
                script: script.into(),
                script_path: None,
                args: None,
                resume_from_run_id: Some("wf-999".into()),
                max_concurrent: 2,
                prefix_stagger: Duration::ZERO,
                size_guideline: SizeGuideline::Medium,
                size_guideline_explicit: false,
                ultracode: false,
                storage_dir: None,
                cwd: std::env::temp_dir(),
                default_model: "claude-sonnet-5-5".into(),
                default_effort: "medium".into(),
            },
            executor,
            None,
        )
        .unwrap_err();
    assert!(missing.contains("nothing to resume"), "{missing}");
}

#[tokio::test]
async fn workflow_agent_stall_exhaustion_reports_six_attempts() {
    let registry = runtime::WorkflowRegistry::default();
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let executor = Arc::new(MockWorkflowExecutor {
        calls: calls.clone(),
        always_stall: true,
        ..MockWorkflowExecutor::default()
    });
    let launched = registry
            .start_run(
                runtime::LaunchOptions {
                    script: "export const meta = { name: 'stall', description: 'stall test' }\nreturn await agent('slow');".into(),
                    script_path: None,
                    args: None,
                    resume_from_run_id: None,
                    max_concurrent: 1,
                    prefix_stagger: Duration::ZERO,
                    size_guideline: SizeGuideline::Medium,
                    size_guideline_explicit: false,
                    ultracode: false,
                    storage_dir: None,
                    cwd: std::env::temp_dir(),
                    default_model: "claude-sonnet-5-5".into(),
                    default_effort: "medium".into(),
                },
                executor,
                None,
            )
            .unwrap();
    for _ in 0..80 {
        if registry
            .get(&launched.run_id)
            .is_some_and(|snap| !snap.status.is_live())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let snap = registry.get(&launched.run_id).unwrap();
    assert_eq!(snap.status, runtime::RunStatus::Failed);
    assert!(
        snap.error
            .as_deref()
            .unwrap_or("")
            .contains("agent stalled on all 6 attempts"),
        "{:?}",
        snap.error
    );
    assert_eq!(calls.lock().unwrap().len(), 6);
}

#[tokio::test]
async fn agent_api_errors_resolve_to_null_and_other_failures_reject() {
    let registry = runtime::WorkflowRegistry::default();
    let executor = Arc::new(MockWorkflowExecutor {
        fail_on: Some("FAIL".into()),
        api_error_on: Some("API".into()),
        ..MockWorkflowExecutor::default()
    });
    let launched = registry
            .start_run(
                options("export const meta = { name: 'nulls', description: 'null results' }\nconst a = await agent('API-direct');\nconst b = await parallel([() => agent('FAIL-inside')]);\nreturn { a, b }"),
                executor.clone(),
                None,
            )
            .unwrap();
    let snap = finished(&registry, &launched.run_id).await;
    assert_eq!(
        snap.status,
        runtime::RunStatus::Completed,
        "{:?}",
        snap.error
    );
    assert_eq!(snap.result, Some(json!({ "a": null, "b": [null] })));
    assert_eq!(snap.agents[0].status, runtime::AgentStatus::Failed);
    assert_eq!(snap.agents[0].error.as_deref(), Some("overloaded"));

    let launched = registry
            .start_run(
                options("export const meta = { name: 'reject', description: 'direct failure' }\nreturn await agent('FAIL-direct')"),
                executor,
                None,
            )
            .unwrap();
    let snap = finished(&registry, &launched.run_id).await;
    assert_eq!(snap.status, runtime::RunStatus::Failed);
    assert!(
        snap.error.as_deref().unwrap_or("").contains("mock failure"),
        "{:?}",
        snap.error
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_agent_records_follow_their_start_order() {
    let registry = runtime::WorkflowRegistry::default();
    let launched = registry
            .start_run(
                options("export const meta = { name: 'order', description: 'record order' }\nreturn await pipeline(Array.from({ length: 64 }, (_, i) => i), (i) => agent('item-' + i))"),
                Arc::new(MockWorkflowExecutor::default()),
                None,
            )
            .unwrap();
    let snap = finished(&registry, &launched.run_id).await;
    assert_eq!(
        snap.status,
        runtime::RunStatus::Completed,
        "{:?}",
        snap.error
    );
    assert_eq!(snap.agents.len(), 64);
    for (index, agent) in snap.agents.iter().enumerate() {
        assert_eq!(agent.id, format!("a{}", index + 1));
        assert_eq!(agent.prompt, format!("item-{index}"));
        assert_eq!(agent.result, Some(json!(format!("done:item-{index}"))));
    }
}

#[tokio::test]
async fn a_refused_background_launch_finishes_the_run() {
    let registry = runtime::WorkflowRegistry::default();
    let tasks = crate::background_tasks::Tasks::with_budget(Some(0.0), None);
    let error = registry
        .start_run(
            options("export const meta = { name: 'refused', description: 'no budget' }\nreturn 1"),
            Arc::new(MockWorkflowExecutor::default()),
            Some(&tasks),
        )
        .unwrap_err();
    assert!(error.contains("could not start"), "{error}");
    let runs = registry.list();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, runtime::RunStatus::Failed);
    assert!(!registry.has_live_runs());
}

#[tokio::test]
async fn ending_the_script_stops_agents_it_left_running() {
    let registry = runtime::WorkflowRegistry::default();
    let dropped = Arc::new(AtomicUsize::new(0));
    let launched = registry
            .start_run(
                options("export const meta = { name: 'early', description: 'early return' }\nagent('slow');\nawait agent('quick');\nreturn 'early'"),
                Arc::new(MockWorkflowExecutor {
                    dropped: dropped.clone(),
                    ..MockWorkflowExecutor::default()
                }),
                None,
            )
            .unwrap();
    let snap = finished(&registry, &launched.run_id).await;
    assert_eq!(snap.status, runtime::RunStatus::Completed);
    assert_eq!(snap.result, Some(json!("early")));
    assert_eq!(snap.agents[0].status, runtime::AgentStatus::Stopped);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn stopping_a_run_ends_a_script_stuck_in_a_builtin_call() {
    let registry = runtime::WorkflowRegistry::default();
    let launched = registry
            .start_run(
                options("export const meta = { name: 'stuck', description: 'backtracking' }\nreturn /(a+)+$/.test('a'.repeat(40) + 'b')"),
                Arc::new(MockWorkflowExecutor::default()),
                None,
            )
            .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    registry.stop_run(&launched.run_id).unwrap();
    let started = std::time::Instant::now();
    let snap = finished(&registry, &launched.run_id).await;
    assert_eq!(snap.status, runtime::RunStatus::Stopped);
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    for _ in 0..200 {
        if snap.error.is_some() || registry.get(&launched.run_id).unwrap().error.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        registry.get(&launched.run_id).unwrap().error.as_deref(),
        Some("Workflow stopped.")
    );
}
