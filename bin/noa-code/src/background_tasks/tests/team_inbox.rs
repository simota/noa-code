use super::super::handoff::TeamOffer;
use super::*;
use noa_code_agent::Delegation;
use noa_code_core::{Block, ToolDisposition, ToolOutput};
use noa_code_tools::ClaudePermissionMode;
use serde_json::{Value, json};

#[tokio::test]
async fn a_teammate_can_answer_pending_plan_and_shutdown_requests_after_handoff() {
    let home = noa_code_tools::tempdir().unwrap();
    let root = home.path().join(".claude");
    let session = "12345678-0000-0000-0000-000000000001";
    let waiting = |job: Job| -> Delegation {
        Box::pin(async move {
            job.interrupt.until(std::future::pending::<()>()).await;
            ToolOutput::ok("Stopped.")
        })
    };
    let source = Tasks::default();
    source
        .configure_team(root.clone(), || Ok(session.into()))
        .unwrap();
    let spawn = spec();
    let id = spawn.id.clone();
    assert!(!source.launch_teammate(spawn, None, waiting).is_error);
    let job = source.teammates().pop().unwrap();
    job.cycle_teammate_permission_mode().unwrap();
    job.cycle_teammate_permission_mode().unwrap();
    job.mark_working();
    let plan = "Check the revised API contract.";
    assert!(!source.submit_teammate_plan(&job, plan, true).is_error);
    let ToolDisposition::Completed(Some(shutdown)) = source
        .request_teammate_shutdown("worker", Some("Review is finished"))
        .disposition
    else {
        panic!("expected a shutdown request");
    };
    let shutdown_id = shutdown["request_id"].as_str().unwrap();
    assert_eq!(job.take_messages(false).len(), 1);
    assert!(source.freeze_handoff_mailbox(&job));
    let team = TeamOffer {
        source: source.clone(),
        session: session.into(),
    }
    .record();
    let state = job.carried_teammate().unwrap().record();
    drop(source.release_team());
    let destination = Tasks::default();
    destination
        .configure_team(root.clone(), || Ok(session.into()))
        .unwrap();
    destination.receive_team(CarriedTeam::from_record(&team).unwrap());
    assert!(destination.has_plan_review_notification());
    let notice = destination.notifications().pop().unwrap();
    let plan_id = notice.split('"').nth(1).unwrap();
    assert!(notice.contains(plan));
    let spawn = || Spawn {
        id: id.clone(),
        ..spec()
    };
    assert!(
        !destination
            .receive_teammate(
                spawn(),
                CarriedTeammate::from_record(&state).unwrap(),
                waiting
            )
            .is_error
    );
    let moved = destination.teammates().pop().unwrap();
    assert_eq!(moved.teammate_status(), "awaiting plan review");
    assert!(moved.take_messages(false).is_empty());
    assert!(
        destination
            .respond_to_teammate_plan("worker", shutdown_id, true, None)
            .is_error
    );
    assert!(
        destination
            .respond_to_shutdown(&id, plan_id, true, None)
            .is_error
    );
    assert!(
        !destination
            .respond_to_teammate_plan("worker", plan_id, true, None)
            .is_error
    );
    assert!(destination.freeze_handoff_mailbox(&moved));
    let approved = moved.carried_teammate().unwrap().record();
    destination.reopen_handoff_mailbox(&moved);
    assert_eq!(
        moved.teammate_permission_mode(None),
        ClaudePermissionMode::Plan
    );
    destination.cancel_and_wait().await;
    drop(destination.release_team());
    let resumed = Tasks::default();
    resumed.configure_team(root, || Ok(session.into())).unwrap();
    assert!(
        !resumed
            .receive_teammate(
                spawn(),
                CarriedTeammate::from_record(&approved).unwrap(),
                waiting
            )
            .is_error
    );
    let moved_again = resumed.teammates().pop().unwrap();
    assert_eq!(
        moved_again.teammate_permission_mode(None),
        ClaudePermissionMode::Plan
    );
    assert!(
        resumed
            .submit_teammate_plan(&moved_again, "A different plan", true)
            .content
            .contains("already reviewing")
    );
    let reply = moved_again.take_user_prompt().unwrap();
    assert!(
        matches!(&reply[..], [Block::ModelContext(text)] if text.contains(plan_id) && text.contains(plan) && text.contains("approved"))
    );
    assert!(moved_again.take_user_prompt().is_none());
    assert_eq!(
        moved_again.teammate_permission_mode(None),
        ClaudePermissionMode::Manual
    );
    assert!(
        !resumed
            .respond_to_shutdown(&id, shutdown_id, true, None)
            .is_error
    );
    assert!(moved_again.is_shutting_down());
    assert!(!resumed.freeze_handoff_mailbox(&moved_again));
    resumed.cancel_and_wait().await;
    resumed.close_team();
    source.cancel_and_wait().await;
}

#[tokio::test]
async fn team_inbox_plan_approval_changes_mode_only_when_the_saved_response_is_consumed() {
    let home = noa_code_tools::tempdir().unwrap();
    let root = home.path().join(".claude");
    let tasks = Tasks::default();
    tasks
        .configure_team(root.clone(), || {
            Ok("12345678-0000-0000-0000-000000000001".into())
        })
        .unwrap();
    let mut spawn = spec();
    spawn.name = Some("researcher".into());
    assert!(
        !tasks
            .launch_teammate(spawn, None, |job| Box::pin(async move {
                job.interrupt.until(std::future::pending::<()>()).await;
                ToolOutput::ok("Stopped.")
            }))
            .is_error
    );
    let job = tasks.teammates().pop().unwrap();
    job.cycle_teammate_permission_mode().unwrap();
    job.cycle_teammate_permission_mode().unwrap();
    job.mark_working();
    let dir = root.join("teams/session-12345678/inboxes");
    let lead = dir.join("team-lead.json");
    std::fs::create_dir_all(&lead).unwrap();
    assert!(tasks.submit_teammate_plan(&job, "# Plan", true).is_error);
    assert!(!tasks.has_plan_review_notification());
    assert_eq!(
        job.teammate_permission_mode(None),
        ClaudePermissionMode::Plan
    );
    std::fs::remove_dir(&lead).unwrap();
    assert!(!tasks.submit_teammate_plan(&job, "# Plan", true).is_error);
    let request = tasks.notifications().pop().unwrap();
    let id = request.split('"').nth(1).unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(&lead).unwrap()).unwrap();
    let submitted: Value = serde_json::from_str(saved[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(submitted["type"], "plan_approval_request");
    assert_eq!(submitted["request_id"], id);
    assert_eq!(saved[0]["read"], true);
    let target = dir.join("researcher.json");
    std::fs::create_dir(&target).unwrap();
    assert!(
        tasks
            .respond_to_teammate_plan(&job.id, id, true, None)
            .is_error
    );
    assert!(job.take_user_prompt().is_none());
    assert_eq!(
        job.teammate_permission_mode(None),
        ClaudePermissionMode::Plan
    );
    std::fs::remove_dir(&target).unwrap();
    assert!(
        !tasks
            .respond_to_teammate_plan(&job.id, id, true, None)
            .is_error
    );
    assert!(
        tasks
            .respond_to_teammate_plan(&job.id, id, true, None)
            .is_error
    );
    assert_eq!(
        job.teammate_permission_mode(None),
        ClaudePermissionMode::Plan
    );
    let response = job.take_user_prompt().unwrap();
    assert!(matches!(&response[..], [Block::ModelContext(text)] if text.contains("approved")));
    let saved: Value = serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
    let approved: Value = serde_json::from_str(saved[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(approved["type"], "plan_approval_response");
    assert_eq!(approved["request_id"], id);
    assert_eq!(approved["approve"], true);
    assert_eq!(saved[0]["read"], true);
    assert_eq!(
        job.teammate_permission_mode(None),
        ClaudePermissionMode::Manual
    );
    tasks.cancel_and_wait().await;
    tasks.close_team();
}

#[tokio::test]
async fn a_teammate_launched_in_lead_plan_mode_exits_to_manual_without_a_review_prompt() {
    let tasks = Tasks::default();
    let mut spawn = spec();
    spawn.name = Some("researcher".into());
    assert!(
        !tasks
            .launch_planning_teammate(spawn, None, |job| Box::pin(async move {
                job.interrupt.until(std::future::pending::<()>()).await;
                ToolOutput::ok("Stopped.")
            }))
            .is_error
    );
    let job = tasks.teammates().pop().unwrap();
    let lead = Some(ClaudePermissionMode::Plan);
    assert_eq!(
        job.teammate_permission_mode(lead),
        ClaudePermissionMode::Plan
    );
    let output = tasks.submit_teammate_plan(&job, "# Plan", false);
    assert!(!output.is_error, "{}", output.content);
    assert!(output.content.contains("automatically approved"));
    assert_eq!(
        job.teammate_permission_mode(lead),
        ClaudePermissionMode::Manual
    );
    assert!(!tasks.has_plan_review_notification());
    assert!(tasks.take_context_only()[0].contains("# Plan"));
    assert_eq!(
        job.teammate_permission_mode(Some(ClaudePermissionMode::Auto)),
        ClaudePermissionMode::Auto,
    );
    tasks.cancel_and_wait().await;
}

#[tokio::test]
async fn team_inbox_messages_reach_peers_by_name_and_the_lead_by_role() {
    let home = noa_code_tools::tempdir().unwrap();
    let root = home.path().join(".claude");
    let tasks = Tasks::default();
    tasks
        .configure_team(root.clone(), || {
            Ok("12345678-0000-0000-0000-000000000001".into())
        })
        .unwrap();
    let directory = root.join("teams/session-12345678/inboxes");
    let open = |recipient| -> Value {
        serde_json::from_slice(&std::fs::read(directory.join(recipient)).unwrap()).unwrap()
    };
    let mut first = spec();
    first.name = Some("researcher".into());
    let first_id = first.id.clone();
    let mut second = spec();
    second.name = Some("reviewer".into());
    second.limit = Some(2);
    let second_id = second.id.clone();
    let wait = |job: Job| {
        Box::pin(async move {
            job.interrupt.until(std::future::pending::<()>()).await;
            ToolOutput::ok("Stopped.")
        }) as Delegation
    };
    assert!(!tasks.launch_teammate(first, None, wait).is_error);
    assert!(!tasks.launch_teammate(second, None, wait).is_error);
    let peer = tasks
        .send_team_message(&first_id, "reviewer", "Check <fixture>.")
        .await
        .unwrap();
    assert!(!peer.is_error);
    let messages = open("reviewer.json");
    assert_eq!(messages[0]["from"], "researcher");
    assert_eq!(messages[0]["text"], "Check <fixture>.");
    assert_eq!(messages[0]["read"], false);
    let mut rows = messages.as_array().unwrap().clone();
    rows.insert(0, json!({"from": "broken", "text": 42}));
    std::fs::write(
        directory.join("reviewer.json"),
        serde_json::to_vec(&rows).unwrap(),
    )
    .unwrap();
    let [target]: [Job; 1] = tasks.matching(&second_id, &[]).try_into().ok().unwrap();
    let inbox = target.take_messages(false);
    assert_eq!(inbox.len(), 1);
    assert!(inbox[0].contains("Message from teammate researcher."));
    assert!(inbox[0].contains("<message>Check &lt;fixture&gt;.</message>"));
    let messages = open("reviewer.json");
    assert_eq!(messages.as_array().unwrap().len(), 1);
    assert_eq!(messages[0]["read"], true);
    let lead = tasks
        .send_team_message(&second_id, "team-lead", "Review complete.")
        .await
        .unwrap();
    assert!(!lead.is_error);
    assert_eq!(open("team-lead.json")[0]["read"], false);
    let notifications = tasks.notifications();
    assert_eq!(notifications.len(), 1);
    assert!(notifications[0].contains("Message from teammate reviewer."));
    assert!(notifications[0].contains("<message>Review complete.</message>"));
    assert_eq!(open("team-lead.json")[0]["read"], true);
    tasks.cancel_and_wait().await;
    tasks.close_team();
}

#[tokio::test]
async fn team_inbox_write_failure_rejects_user_and_agent_messages_without_delivery() {
    let home = noa_code_tools::tempdir().unwrap();
    let root = home.path().join(".claude");
    let tasks = Tasks::default();
    tasks
        .configure_team(root.clone(), || {
            Ok("12345678-0000-0000-0000-000000000001".into())
        })
        .unwrap();
    let spawn = spec();
    let output = tasks.launch_teammate(spawn, None, |job| {
        Box::pin(async move {
            job.interrupt.until(std::future::pending::<()>()).await;
            ToolOutput::ok("Stopped.")
        })
    });
    assert!(!output.is_error);
    let inbox = root.join("teams/session-12345678/inboxes/worker.json");
    std::fs::create_dir_all(&inbox).unwrap();
    let job = tasks.teammates().pop().unwrap();
    assert!(job.deliver("Do the work.").await.unwrap().is_error);
    assert!(
        job.send_user_prompt("User draft", vec![Block::Text("User draft".into())])
            .is_err()
    );
    assert!(job.take_user_prompt().is_none());
    assert!(job.take_messages(false).is_empty());
    std::fs::remove_dir(&inbox).unwrap();
    job.send_user_prompt("User draft", vec![Block::Text("User draft".into())])
        .unwrap();
    let pending: Value = serde_json::from_slice(&std::fs::read(&inbox).unwrap()).unwrap();
    assert_eq!(pending[0]["from"], "user");
    assert_eq!(pending[0]["text"], "User draft");
    assert_eq!(pending[0]["read"], false);
    assert_eq!(
        job.take_user_prompt(),
        Some(vec![Block::Text("User draft".into())])
    );
    assert!(!job.deliver("Do the work.").await.unwrap().is_error);
    assert_eq!(job.take_messages(false).len(), 1);
    tasks.cancel_and_wait().await;
    tasks.close_team();
}

#[tokio::test]
async fn team_inbox_shutdown_commits_approval_even_when_confirmation_cannot_be_saved() {
    let home = noa_code_tools::tempdir().unwrap();
    let root = home.path().join(".claude");
    let tasks = Tasks::default();
    tasks
        .configure_team(root.clone(), || {
            Ok("12345678-0000-0000-0000-000000000001".into())
        })
        .unwrap();
    assert!(
        !tasks
            .launch_teammate(spec(), None, |job| {
                Box::pin(async move {
                    job.interrupt.until(std::future::pending::<()>()).await;
                    ToolOutput::ok("Stopped.")
                })
            })
            .is_error
    );
    let dir = root.join("teams/session-12345678/inboxes");
    let target = dir.join("worker.json");
    std::fs::create_dir_all(&target).unwrap();
    assert!(
        tasks
            .request_teammate_shutdown("worker", Some("Done"))
            .is_error
    );
    let job = tasks.teammates().pop().unwrap();
    assert!(job.take_messages(false).is_empty());
    std::fs::remove_dir(&target).unwrap();
    let request = tasks.request_teammate_shutdown("worker", Some("Done"));
    let ToolDisposition::Completed(Some(response)) = request.disposition else {
        panic!("expected a saved shutdown request");
    };
    let id = response["request_id"].as_str().unwrap();
    assert_eq!(job.take_messages(false).len(), 1);
    let saved: Value = serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
    let shutdown: Value = serde_json::from_str(saved[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(shutdown["type"], "shutdown_request");
    assert_eq!(shutdown["request_id"], id);
    assert_eq!(saved[0]["read"], true);
    let lead = dir.join("team-lead.json");
    std::fs::create_dir(&lead).unwrap();
    assert!(
        tasks
            .respond_to_shutdown(&job.id, id, false, Some("Still working"))
            .is_error
    );
    assert!(!job.is_shutting_down());
    let approval = tasks.respond_to_shutdown(&job.id, id, true, None);
    assert!(approval.is_error);
    assert!(
        approval
            .content
            .contains("confirmation could not be written")
    );
    assert!(job.is_shutting_down());
    assert!(tasks.notifications().is_empty());
    tasks.cancel_and_wait().await;
    tasks.close_team();
}
