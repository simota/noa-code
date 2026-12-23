use std::collections::BTreeMap;
use std::path::PathBuf;

use noa_code_agent::Interrupt;
use noa_code_core::ToolOutput;
use serde_json::json;

use super::*;
use crate::managed_sessions;

#[tokio::test]
async fn a_handoff_waits_for_both_agents_and_preserves_their_relationship() {
    let tasks = Tasks::default();
    let mut parent = spec();
    parent.limit = Some(2);
    let parent_id = parent.id.clone();
    let child = Spawn {
        ancestors: vec![parent_id.clone()],
        depth: 2,
        limit: Some(2),
        ..spec()
    };
    let child_id = child.id.clone();
    let mut pending = Vec::new();
    for agent in [parent, child] {
        let (resume, paused) = tokio::sync::oneshot::channel();
        let (enabled, running) = tokio::sync::oneshot::channel();
        let worker = tasks.clone();
        assert!(
            !tasks
                .launch(agent, move |job| Box::pin(async move {
                    let control = job.handoff.as_ref().unwrap();
                    control.enable();
                    enabled.send(()).unwrap();
                    paused.await.unwrap();
                    assert!(worker.freeze_handoff_mailbox(&job));
                    assert!(control.settle(true).await);
                    ToolOutput::ok("Transferred")
                }))
                .is_error
        );
        running.await.unwrap();
        pending.push(resume);
    }
    let offer = tasks.offer_handoff(&BTreeMap::new()).unwrap();
    assert_eq!(offer.agents.len(), 2);
    let child_record = offer
        .agents
        .iter()
        .find(|agent| agent.id() == child_id)
        .unwrap()
        .record();
    assert_eq!(child_record["ancestors"], json!([parent_id]));
    pending.remove(0).send(()).unwrap();
    {
        use std::time::Duration;

        let mut ready = std::pin::pin!(offer.ready());
        assert!(
            tokio::time::timeout(Duration::from_millis(15), ready.as_mut())
                .await
                .is_err()
        );
        pending.pop().unwrap().send(()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(2), ready)
                .await
                .unwrap()
        );
    }
    tasks.release_handoff(offer);
    assert!(!tasks.has_running_tasks());
    assert!(!tasks.has_notifications());
}

#[tokio::test]
async fn a_handoff_lists_monitors_and_their_owning_agent_but_blocks_other_tasks() {
    let tasks = Tasks::default();
    let agent = managed_sessions::random_session_id().unwrap();
    let monitor = managed_sessions::random_session_id().unwrap();
    let shell = managed_sessions::random_session_id().unwrap();
    let output = tasks.launch(
        Spawn {
            id: agent.clone(),
            description: "Inspect logs".into(),
            name: None,
            agent_type: "test".into(),
            ancestors: Vec::new(),
            depth: 1,
            limit: Some(1),
            transcript: None,
            skill: None,
        },
        |_| Box::pin(std::future::pending()),
    );
    assert!(!output.is_error);
    let owner = tasks.child_shell_scope(&agent, None);
    CHILD_SHELL
        .scope(owner.owner(), async {
            tasks.adopt_monitor(
                monitor.clone(),
                "Follow log".into(),
                Interrupt::default(),
                PathBuf::new(),
                std::future::pending(),
            );
        })
        .await;
    let stops = tasks
        .handoff_stops()
        .expect("monitor can stop with its owner");
    assert_eq!(stops.len(), 2);
    assert!(stops[&agent].contains("Inspect logs"));
    assert_eq!(stops[&monitor], "Monitor Follow log");
    assert!(tasks.offer_handoff(&BTreeMap::new()).is_err());
    assert!(tasks.approve_handoff(|_| Ok(false)).unwrap().is_none());
    assert_eq!(tasks.handoff_stops().unwrap(), stops);
    assert_eq!(tasks.approve_handoff(|_| Ok(true)).unwrap(), Some(stops));
    tasks.adopt_shell(
        shell,
        "unrelated shell".into(),
        Interrupt::default(),
        false,
        None,
        std::future::pending(),
    );
    assert!(
        tasks
            .approve_handoff(|_| panic!("shell cannot transfer"))
            .is_err()
    );
}
