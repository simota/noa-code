use super::*;
use noa_code_agent::{BUDGET_LIMIT_REACHED, Delegation, Interrupt, RecordedUsage};
use noa_code_core::ToolOutput;
use noa_code_tools::ApprovalRequest;

#[tokio::test]
async fn stopping_subagents_requires_a_fresh_confirmation_and_spares_unrelated_work() {
    use std::time::{Duration, Instant};

    let tasks = Tasks::default();
    let wait = |interrupt: Interrupt| async move {
        interrupt.until(std::future::pending::<()>()).await;
        ToolOutput::error("Interrupted.")
    };
    let root = Spawn {
        limit: None,
        ..spec()
    };
    let id = root.id.clone();
    let scope = tasks.child_shell_scope(&id, None);
    let paused = |job: Job| -> Delegation { Box::pin(wait(job.interrupt)) };
    assert!(!tasks.launch(root, paused).is_error);
    assert!(
        !tasks
            .launch(
                Spawn {
                    limit: None,
                    ancestors: vec![id.clone()],
                    ..spec()
                },
                paused,
            )
            .is_error
    );
    let child_shell = Interrupt::default();
    CHILD_SHELL
        .scope(scope.owner(), async {
            tasks.adopt_shell(
                "child-shell".into(),
                "Child shell".into(),
                child_shell.clone(),
                false,
                None,
                wait(child_shell.clone()),
            );
        })
        .await;
    let parent_shell = Interrupt::default();
    tasks.adopt_shell(
        "parent-shell".into(),
        "Parent shell".into(),
        parent_shell.clone(),
        false,
        None,
        wait(parent_shell.clone()),
    );
    let now = Instant::now();
    let confirmation = "Repeat the shortcut within 3s to stop background subagents.";
    assert_eq!(tasks.confirm_stop_agents(now), confirmation);
    assert_eq!(tasks.matching(&id, &[]).len(), 1);
    assert_eq!(
        tasks.confirm_stop_agents(now + Duration::from_secs(3)),
        confirmation
    );
    assert!(!child_shell.requested());
    assert_eq!(
        tasks.confirm_stop_agents(now + Duration::from_secs(4)),
        "Stop requested for 2 background subagents.",
    );
    assert!(child_shell.requested());
    assert!(!parent_shell.requested());
    tasks.cancel_and_wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_subagents_withdraws_the_current_and_queued_permissions() {
    let tasks = Tasks::default();
    for _ in 0..2 {
        let agent = Spawn {
            limit: None,
            ..spec()
        };
        assert!(
            !tasks
                .launch(agent, |_| Box::pin(async {
                    let allow = noa_code_tools::request_approval(
                        |_| panic!("the subagent bypassed the approval broker"),
                        ApprovalRequest::Tool {
                            name: "Write",
                            target: "fixture.txt",
                        },
                    );
                    assert!(!allow);
                    ToolOutput::error("Permission withdrawn.")
                }))
                .is_error
        );
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let queued = tasks.0.permission.notified();
            if tasks.0.data.lock().unwrap().approvals.len() == 2 {
                break;
            }
            queued.await;
        }
    })
    .await
    .unwrap();
    tasks.service_approvals(
        |_| {
            let open = active_approval().expect("background approval");
            let now = std::time::Instant::now();
            assert!(
                open.tasks
                    .confirm_stop_agents(now)
                    .starts_with("Repeat the shortcut")
            );
            assert!(!open.interrupt.requested());
            assert_eq!(
                open.tasks.confirm_stop_agents(now),
                "Stop requested for 2 background subagents.",
            );
            assert!(open.interrupt.requested());
            true
        },
        true,
    );
    assert!(active_approval().is_none());
    tasks.wait_until(|data| data.running.is_empty()).await;
    assert_eq!(
        tasks
            .notifications()
            .join("\n")
            .matches("Permission withdrawn.")
            .count(),
        2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawning_returns_before_completion_and_stopping_releases_the_concurrent_slot() {
    let tasks = Tasks::default();
    let started = tasks.launch(spec(), |job| {
        Box::pin(async move {
            job.interrupt.until(std::future::pending::<()>()).await;
            ToolOutput::error("Interrupted.")
        })
    });
    assert!(!started.is_error);
    assert_eq!(tasks.matching("worker", &[]).len(), 1);
    assert!(tasks.command(Command::List).contains("running  "));
    assert!(tasks.command(Command::List).contains("worker"));
    assert!(
        tasks
            .launch(spec(), |_| panic!("concurrency limit"))
            .is_error
    );
    let id = tasks.stop("worker").unwrap();
    assert!(started.content.contains(&id));
    assert!(tasks.wait_for_report().await);
    let events = tasks.events();
    assert!(matches!(&events[0], Event::Started(message) if message["task_id"] == id));
    assert!(matches!(&events[1], Event::Finished{sdk,..}
        if sdk["task_id"] == id && sdk["status"] == "stopped"));
    assert!(tasks.matching("worker", &[]).is_empty());
    assert!(tasks.command(Command::Show(&id)).contains("Interrupted."));
    assert!(tasks.has_notifications());
    assert_eq!(tasks.notifications().len(), 1);
    tasks.reset().await;
    assert_eq!(
        tasks.command(Command::List),
        "No background tasks in this conversation."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interactive_service_keeps_tasks_running_between_foreground_turns() {
    let tasks = Tasks::default();
    let (release, gate) = tokio::sync::oneshot::channel();
    assert!(
        !tasks
            .launch(spec(), |job| Box::pin(async move {
                match job.interrupt.until(gate).await {
                    Some(Ok(())) => ToolOutput::ok("Completed later."),
                    _ => ToolOutput::error("Cancelled."),
                }
            }))
            .is_error
    );
    let result = tasks
        .serve(
            |_| false,
            false,
            true,
            std::future::ready("first turn returned"),
        )
        .await;
    assert_eq!(result, "first turn returned");
    assert_eq!(tasks.matching("worker", &[]).len(), 1);
    release.send(()).unwrap();
    assert!(tasks.wait_for_report().await);
    assert!(
        tasks
            .command(Command::Show("worker"))
            .contains("Completed later.")
    );
    assert!(tasks.needs_attention());
    tasks.events();
    assert!(!tasks.needs_attention());
    assert!(tasks.has_notifications());
}

#[tokio::test]
async fn counted_usage_cancels_background_workers_and_rejects_new_ones() {
    let tasks = Tasks::with_budget(Some(0.003), None);
    let work = tasks.launch(spec(), |job| {
        Box::pin(async move {
            job.interrupt.until(std::future::pending::<()>()).await;
            ToolOutput::error("Cancelled.")
        })
    });
    assert!(!work.is_error);
    tasks.record_usage(&RecordedUsage {
        model: Some("claude-sonnet-4-6".into()),
        tokens: noa_code_core::TokenUsage {
            input_tokens: Some(1000),
            output_tokens: Some(0),
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(
        tasks.launch(spec(), |_| panic!("worker launched above the limit")),
        ToolOutput::error(BUDGET_LIMIT_REACHED)
    );
    tasks.wait_until(|data| data.running.is_empty()).await;
    assert!(
        tasks
            .events()
            .iter()
            .any(|event| matches!(event, Event::Finished { sdk } if sdk["status"] == "stopped"))
    );
}

#[tokio::test]
async fn cancellation_reports_queued_messages_that_were_not_processed() {
    let tasks = Tasks::default();
    assert!(
        !tasks
            .launch(spec(), |job| Box::pin(async move {
                job.interrupt.until(std::future::pending::<()>()).await;
                ToolOutput::error("Interrupted.")
            }))
            .is_error
    );
    let [job]: [Job; 1] = tasks.matching("worker", &[]).try_into().ok().unwrap();
    assert!(!job.deliver("Pending instruction").await.unwrap().is_error);
    tasks.stop(&job.id).unwrap();
    assert!(tasks.wait_for_report().await);
    let reports = tasks.notifications();
    assert!(reports[0].contains("1 queued message(s) were not processed"));
    assert!(!reports[0].contains("Pending instruction"));
}
