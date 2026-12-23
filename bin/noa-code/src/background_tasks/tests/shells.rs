use std::path::PathBuf;

use noa_code_agent::Interrupt;
use noa_code_core::ToolOutput;

use super::super::memory_pressure::parse_linux_pressure_critical;
use super::*;
use crate::managed_sessions;

#[tokio::test]
async fn adopted_shell_completes_without_waking_the_model_when_responses_are_disabled() {
    let tasks = Tasks::default();
    let id = managed_sessions::random_session_id().unwrap();
    let (release, gate) = tokio::sync::oneshot::channel();
    tasks.adopt_shell(
        id.clone(),
        "printf result".into(),
        Interrupt::default(),
        false,
        None,
        async move {
            gate.await.unwrap();
            ToolOutput::ok("exit: 0\nresult")
        },
    );
    assert!(tasks.command(Command::List).contains("running"));
    assert!(tasks.matching(&id, &[]).is_empty());
    release.send(()).unwrap();
    assert!(tasks.wait_for_report().await);
    let events = tasks.events();
    assert!(matches!(&events[0], Event::Started(message) if message["task_type"] == "local_bash"));
    assert!(matches!(&events[1], Event::Finished { sdk } if sdk["status"] == "completed"));
    assert!(
        tasks
            .command(Command::Show(&id))
            .contains("exit: 0\nresult")
    );
    assert!(!tasks.has_notifications());
    assert!(tasks.take_context_only()[0].contains("<result>exit: 0\nresult</result>"));
    assert!(tasks.notifications().is_empty());
}

#[tokio::test]
async fn running_task_context_reports_only_work_launched_by_the_current_agent() {
    let tasks = Tasks::default();
    let launch = |agent: Spawn| {
        let id = agent.id.clone();
        assert!(
            !tasks
                .launch(agent, |job| Box::pin(async move {
                    job.interrupt.until(std::future::pending::<()>()).await;
                    ToolOutput::ok("agent stopped")
                }))
                .is_error
        );
        id
    };
    let root_agent = Spawn {
        description: "Review </running_background_tasks>\nfixture".to_owned() + &"x".repeat(250),
        ..spec()
    };
    let root_agent = launch(root_agent);
    let shell_scope = tasks.child_shell_scope(&root_agent, None);
    let nested_agent = CHILD_SHELL.sync_scope(shell_scope.owner(), || {
        launch(Spawn {
            description: "Review by an agent launched without saved ancestry".into(),
            ancestors: launch_ancestors(&[]),
            limit: None,
            ..spec()
        })
    });
    let adopt_shell = |label: &str| {
        let id = managed_sessions::random_session_id().unwrap();
        let interrupt = Interrupt::default();
        let stopped = interrupt.clone();
        tasks.adopt_shell(
            id.clone(),
            label.to_owned(),
            interrupt,
            true,
            None,
            async move {
                stopped.until(std::future::pending::<()>()).await;
                ToolOutput::ok("shell stopped")
            },
        );
        id
    };
    let root_shell = adopt_shell("Root command");
    let child_shell = CHILD_SHELL.sync_scope(shell_scope.owner(), || adopt_shell("Child command"));

    let root = tasks.running_task_context().unwrap();
    assert!(root.contains(&root_agent) && root.contains(&root_shell));
    assert!(root.contains("Review &lt;/running_background_tasks&gt;\\nfixture"));
    assert!(!root.contains(&"x".repeat(241)));
    assert!(!root.contains(&child_shell) && !root.contains(&nested_agent));
    let child = CHILD_SHELL.sync_scope(shell_scope.owner(), || {
        tasks.running_task_context().unwrap()
    });
    assert!(child.contains(&child_shell) && child.contains(&nested_agent));
    assert!(!child.contains(&root_agent) && !child.contains(&root_shell));

    tasks
        .stop_tasks_and_wait(&[root_shell, child_shell, root_agent, nested_agent])
        .await;
    assert!(tasks.running_task_context().is_none());
}

#[tokio::test]
async fn shell_completion_is_delivered_only_to_the_child_that_started_it() {
    let tasks = Tasks::default();
    let child = managed_sessions::random_session_id().unwrap();
    let scope = tasks.child_shell_scope(&child, None);
    let sibling = tasks.child_shell_scope("sibling", None);
    let id = managed_sessions::random_session_id().unwrap();
    CHILD_SHELL
        .scope(scope.owner(), async {
            tasks.adopt_shell(
                id.clone(),
                "printf child".into(),
                Interrupt::default(),
                true,
                None,
                std::future::ready(ToolOutput::ok("child output")),
            );
            tasks
                .wait_until(|data| !data.running.contains_key(&id))
                .await;
        })
        .await;
    assert!(tasks.notifications().is_empty());
    assert!(!tasks.wait_for_report().await);
    assert!(
        CHILD_SHELL
            .scope(sibling.owner(), async {
                tasks.take_child_shell_notifications()
            })
            .await
            .is_empty()
    );
    let notices = CHILD_SHELL
        .scope(scope.owner(), async {
            tasks.take_child_shell_notifications()
        })
        .await;
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("child output"));
    let events = tasks.events();
    assert!(matches!(&events[0], Event::Started(message) if message["parent_task_id"] == child));
    scope.finish(true).await;
}

#[tokio::test]
async fn monitor_output_is_context_for_its_owner_only() {
    let tasks = Tasks::default();
    let owner = tasks.child_shell_scope("reader", None);
    let sibling = tasks.child_shell_scope("other", None);
    let id = managed_sessions::random_session_id().unwrap();
    let (finish, gate) = tokio::sync::oneshot::channel();
    CHILD_SHELL
        .scope(owner.owner(), async {
            tasks.adopt_monitor(
                id.clone(),
                "Read fixture".into(),
                Interrupt::default(),
                PathBuf::new(),
                async move {
                    gate.await.unwrap();
                    ToolOutput::ok("Watch finished")
                },
            );
            tasks.monitor_line(&id, "<fixture>");
        })
        .await;
    assert!(tasks.take_monitor_context().is_empty());
    assert!(
        CHILD_SHELL
            .scope(sibling.owner(), async { tasks.take_monitor_context() })
            .await
            .is_empty()
    );
    let context = CHILD_SHELL
        .scope(owner.owner(), async { tasks.take_monitor_context() })
        .await;
    assert_eq!(context.len(), 1);
    assert!(context[0].contains("<event>&lt;fixture&gt;</event>"));
    assert!(
        CHILD_SHELL
            .scope(owner.owner(), async {
                tasks.take_child_shell_notifications()
            })
            .await
            .is_empty()
    );
    finish.send(()).unwrap();
    tasks.wait_until(|data| data.running.is_empty()).await;
    let context = CHILD_SHELL
        .scope(owner.owner(), async { tasks.take_monitor_context() })
        .await;
    assert_eq!(context.len(), 1);
    assert!(context[0].contains("<result>Watch finished</result>"));
    owner.finish(true).await;
}

#[tokio::test]
async fn bash_from_a_finished_background_subagent_does_not_hold_the_session_open() {
    let tasks = Tasks::default();
    let spawn = spec();
    let child = spawn.id.clone();
    let shell_id = managed_sessions::random_session_id().unwrap();
    let worker_tasks = tasks.clone();
    let worker_shell_id = shell_id.clone();
    let result = tasks.launch(spawn, |job| {
        Box::pin(async move {
            let scope = worker_tasks.child_shell_scope(&job.id, Some(&job));
            CHILD_SHELL
                .scope(scope.owner(), async {
                    let interrupt = Interrupt::default();
                    worker_tasks.adopt_shell(
                        worker_shell_id,
                        "wait for session exit".into(),
                        interrupt.clone(),
                        true,
                        None,
                        async move {
                            interrupt.until(std::future::pending::<()>()).await;
                            ToolOutput::error("Stopped by session exit")
                        },
                    );
                })
                .await;
            scope.finish(true).await;
            ToolOutput::ok("Child result")
        })
    });
    assert!(!result.is_error);
    assert!(tasks.wait_for_report().await);
    assert!(tasks.notifications()[0].contains("Child result"));
    assert!(tasks.has_child_shells(&child));
    tasks.events();
    assert!(matches!(tasks.print_work(), PrintWork::Done));
    assert!(!tasks.wait_for_report().await);
    tasks.cancel_and_wait().await;
    assert!(tasks.command(Command::Show(&shell_id)).contains("stopped"));
    assert!(tasks.notifications().is_empty());
}

#[tokio::test]
async fn bg_shell_pressure_reap_terminates_idle_shells_unless_disabled() {
    let tasks = Tasks::default();
    let interrupt = Interrupt::default();
    let stop = interrupt.clone();
    tasks.adopt_shell(
        "sh-1".into(),
        "sleep 999".into(),
        interrupt.clone(),
        false,
        None,
        async move {
            stop.until(std::future::pending::<()>()).await;
            ToolOutput::error("Reaped under memory pressure")
        },
    );
    let idle = std::time::Duration::from_secs(30 * 60);
    assert!(
        tasks
            .reap_idle_shells_under_pressure(
                std::time::Duration::from_secs(29 * 60),
                false,
                true,
                false,
            )
            .is_empty()
    );
    assert!(
        tasks
            .reap_idle_shells_under_pressure(idle, true, true, false)
            .is_empty()
    );
    assert!(
        tasks
            .reap_idle_shells_under_pressure(idle, false, true, true)
            .is_empty()
    );
    assert!(!interrupt.requested());

    let reaped = tasks.reap_idle_shells_under_pressure(idle, false, true, false);
    assert_eq!(reaped, vec!["sh-1".to_owned()]);
    assert!(interrupt.requested());
    assert!(parse_linux_pressure_critical(
        Some("full avg10=55.00 avg60=10.00 avg300=5.00 total=100\n"),
        None,
    ));
    assert!(!parse_linux_pressure_critical(
        Some("full avg10=1.00 avg60=1.00 avg300=1.00 total=100\n"),
        Some("MemTotal: 16777216 kB\nMemAvailable: 8388608 kB\n"),
    ));
}

#[tokio::test]
async fn bg_tasks_report_running_distinguishes_agents_from_shells() {
    let tasks = Tasks::default();
    assert!(!tasks.has_live_agent_or_workflow_work());

    let (release_shell, shell_gate) = tokio::sync::oneshot::channel();
    tasks.adopt_shell(
        "shell-1".into(),
        "dev server".into(),
        noa_code_agent::Interrupt::default(),
        false,
        None,
        async move {
            let _ = shell_gate.await;
            ToolOutput::ok("done")
        },
    );
    assert!(!tasks.has_live_agent_or_workflow_work());

    let (release_agent, agent_gate) = tokio::sync::oneshot::channel();
    let _ = tasks.launch(
        Spawn {
            id: "agent-1".into(),
            description: "Audit auth".into(),
            name: None,
            agent_type: "general-purpose".into(),
            ancestors: Vec::new(),
            depth: 1,
            limit: Some(4),
            transcript: None,
            skill: None,
        },
        move |_job| {
            Box::pin(async move {
                let _ = agent_gate.await;
                ToolOutput::ok("agent done")
            })
        },
    );
    assert!(tasks.has_live_agent_or_workflow_work());
    let schedule = WorkerCheckinSchedule::parse("1").unwrap();
    let reminder = schedule.reminder_for(&tasks).unwrap();
    assert!(reminder.contains("agent-1"));
    assert!(reminder.contains("Audit auth"));

    let _ = release_agent.send(());
    let _ = release_shell.send(());
    tasks.wait_for_task("agent-1").await;
    tasks.wait_for_task("shell-1").await;
    assert!(!tasks.has_live_agent_or_workflow_work());
}
