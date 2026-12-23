use super::*;
use noa_code_agent::Interrupt;
use noa_code_core::ToolOutput;

#[tokio::test]
async fn worker_reports_subagent_activity_until_its_last_job_finishes() {
    let directory = noa_code_tools::tempdir().unwrap();
    let tasks = Tasks::with_budget(None, Some(directory.path().to_owned()));
    let marker = directory.path().join("active-subagents");
    assert!(!marker.exists());
    let mut releases = Vec::new();
    for _ in 0..2 {
        let agent = Spawn {
            limit: Some(2),
            ..spec()
        };
        let id = agent.id.clone();
        let (release, wait) = tokio::sync::oneshot::channel();
        assert!(
            !tasks
                .launch(agent, |_| Box::pin(async move {
                    wait.await.unwrap();
                    ToolOutput::ok("Finished")
                }))
                .is_error
        );
        assert!(marker.is_file());
        releases.push((id, release));
    }
    for (id, release) in releases {
        release.send(()).unwrap();
        tasks
            .wait_until(|data| !data.running.contains_key(&id))
            .await;
        assert_eq!(marker.is_file(), tasks.has_running_agents());
    }
    assert!(!marker.exists());
}

#[tokio::test]
async fn promoting_a_foreground_agent_releases_the_tool_and_finishes_the_same_work() {
    let tasks = Tasks::default();
    let spec = spec();
    let id = spec.id.clone();
    let parent = Interrupt::default();
    let (started, running) = tokio::sync::oneshot::channel();
    let (release, resume) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn({
        let tasks = tasks.clone();
        let parent = parent.clone();
        async move {
            tasks
                .run_foreground_agent(spec, Some(parent), |job| {
                    let shell = tasks.child_shell_scope(&job.id, Some(&job));
                    Box::pin(async move {
                        assert!(!shell.owner().is_backgrounded());
                        started.send(job.id).unwrap();
                        resume.await.unwrap();
                        assert!(shell.owner().is_backgrounded());
                        assert!(!job.interrupt.requested());
                        ToolOutput::ok("same worker finished")
                    })
                })
                .await
        }
    });
    assert_eq!(running.await.unwrap(), id);
    assert!(tasks.events().is_empty());
    assert!(tasks.promote_foreground_agents());
    let output = tokio::time::timeout(std::time::Duration::from_secs(3), worker)
        .await
        .unwrap()
        .unwrap();
    assert!(output.content.contains(&id));
    assert!(
        output.content.contains("moved to the background"),
        "{}",
        output.content
    );
    assert!(tasks.hook_tasks().iter().any(|task| task["id"] == id));
    parent.request();
    release.send(()).unwrap();
    tasks.wait_until(|data| data.running.is_empty()).await;
    assert!(
        tasks
            .notifications()
            .iter()
            .any(|text| text.contains("same worker finished"))
    );
}

#[tokio::test]
async fn promotion_keeps_the_slot_of_an_already_running_foreground_subagent() {
    let tasks = Tasks::default();
    let (started, running) = tokio::sync::oneshot::channel();
    let (release, resume) = tokio::sync::oneshot::channel();
    let foreground_spec = spec();
    let id = foreground_spec.id.clone();
    let foreground = tokio::spawn({
        let tasks = tasks.clone();
        async move {
            tasks
                .run_foreground_agent(foreground_spec, None, |_job| {
                    Box::pin(async move {
                        started.send(()).unwrap();
                        resume.await.unwrap();
                        ToolOutput::ok("Foreground finished.")
                    })
                })
                .await
        }
    });
    running.await.unwrap();
    let rejected = tasks.launch(spec(), |_| panic!("new agent started at the limit"));
    assert!(
        rejected.is_error && rejected.content.contains("Concurrent subagent limit"),
        "{}",
        rejected.content
    );
    let background = tasks.launch(
        Spawn {
            limit: None,
            ..spec()
        },
        |job| {
            Box::pin(async move {
                job.interrupt.until(std::future::pending::<()>()).await;
                ToolOutput::ok("Stopped.")
            })
        },
    );
    assert!(!background.is_error, "{}", background.content);
    assert!(tasks.promote_foreground_agents());
    let carried = foreground.await.unwrap();
    assert!(carried.content.contains(&id), "{}", carried.content);
    assert_eq!(tasks.hook_tasks().len(), 2);
    release.send(()).unwrap();
    assert!(tasks.wait_for_report().await);
    assert!(tasks.notifications()[0].contains("Foreground finished."));
    tasks.cancel_and_wait().await;
}

#[tokio::test]
async fn inline_resumes_occupy_slots_even_when_the_limit_has_been_reached() {
    let tasks = Tasks::default();
    let foreground = tasks.enter_inline_subagent(Some(1)).unwrap();
    let resumed = tasks.enter_inline_subagent(None).unwrap();
    drop(foreground);
    let blocked = tasks.launch(spec(), |_| {
        panic!("inline continuation should still occupy the only slot")
    });
    assert!(
        blocked.is_error && blocked.content.contains("Concurrent subagent limit"),
        "{}",
        blocked.content
    );
    drop(resumed);
    let started = tasks.launch(spec(), |_| {
        Box::pin(async { ToolOutput::ok("Slot released.") })
    });
    assert!(!started.is_error, "{}", started.content);
    assert!(tasks.wait_for_report().await);
    assert!(tasks.notifications()[0].contains("Slot released."));
}
