use std::sync::Arc;

use noa_code_core::ToolOutput;
use noa_code_tools::PermissionRules;
use serde_json::{Value, json};

use super::*;

fn team_config(root: &std::path::Path, prefix: &str) -> Value {
    let path = root
        .join("teams")
        .join(format!("session-{prefix}"))
        .join("config.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[tokio::test]
async fn team_config_tracks_working_idle_and_departed_members() {
    let home = noa_code_tools::tempdir().unwrap();
    let root = home.path().join(".claude");
    let session = "ab123456-0000-0000-0000-000000000001";
    let tasks = Tasks::default();
    tasks
        .configure_team(root.clone(), || Ok(session.into()))
        .unwrap();
    let config = || team_config(&root, "ab123456");
    assert_eq!(config()["name"], "session-ab123456");
    assert_eq!(config()["leadSessionId"], session);
    assert_eq!(config()["members"][0]["agentType"], "team-lead");
    let spawn = spec();
    let id = spawn.id.clone();
    let output = tasks.launch_teammate(spawn, Some("reviewer".into()), |job| {
        Box::pin(async move {
            job.interrupt.until(std::future::pending::<()>()).await;
            ToolOutput::ok("Stopped.")
        })
    });
    assert!(!output.is_error, "{}", output.content);
    let job = tasks.matching(&id, &[]).pop().unwrap();
    let member = || config()["members"][1].clone();
    assert_eq!(member()["name"], "worker");
    assert_eq!(member()["agentId"], id);
    assert_eq!(member()["agentType"], "reviewer");
    assert_eq!(member()["status"], "working");
    tasks.teammate_idle(&job, "Ready for work");
    assert_eq!(member()["status"], "idle");
    tasks
        .rebind_team(|| Ok(session.to_ascii_uppercase()))
        .unwrap();
    assert_eq!(member()["status"], "idle");
    tasks.teammate_turn_started(&job);
    assert_eq!(member()["status"], "working");
    tasks.cancel_and_wait().await;
    assert_eq!(config()["members"].as_array().unwrap().len(), 1);
    tasks.close_team();
    assert!(!root.join("teams/session-ab123456").exists());
    assert!(root.join("tasks/session-ab123456").is_dir());
}

#[test]
fn team_configuration_write_failure_does_not_launch_a_worker() {
    let home = noa_code_tools::tempdir().unwrap();
    let root = home.path().join(".claude");
    let tasks = Tasks::default();
    tasks
        .configure_team(root.clone(), || {
            Ok("12345678-0000-0000-0000-000000000001".into())
        })
        .unwrap();
    let config = root.join("teams/session-12345678/config.json");
    std::fs::remove_file(&config).unwrap();
    std::fs::create_dir(&config).unwrap();
    let output = tasks.launch_teammate(spec(), None, |_| panic!("teammate launched"));
    assert!(output.is_error);
    assert!(output.content.contains("Cannot record the new teammate"));
    assert!(tasks.teammates().is_empty());
}

#[tokio::test]
async fn team_checklist_survives_closing_and_is_rebound_to_the_resumed_session() {
    let home = noa_code_tools::tempdir().unwrap();
    let root = home.path().join(".claude");
    let first = "12345678-0000-0000-0000-000000000001";
    let second = "87654321-0000-0000-0000-000000000001";
    let tasks = Tasks::default();
    let board = tasks.checklist();
    let existing = json!({"tasks":[{"id":"1","subject":"Keep this task","description":"Persist across sessions",
        "status":"pending","blocks":[],"blockedBy":[]}],"nextId":2});
    board.restore(existing.as_object().unwrap().clone());
    tasks
        .configure_team(root.clone(), || Ok(first.into()))
        .unwrap();
    board.toggle_expanded();
    assert_eq!(board.visible_tasks(1).unwrap()[0].title, "Keep this task");
    let task_file = root.join("tasks/session-12345678/tasks.json");
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&task_file).unwrap()).unwrap(),
        existing
    );
    let create = board
        .tools(
            false,
            Arc::new(PermissionRules::default()),
            |_| true,
            crate::settings::DirectorySettings::default(),
            None,
        )
        .find(|tool| tool.spec().name == "TaskCreate")
        .unwrap();
    let result = create
        .run(
            json!({"subject":"New shared task","description":"Created by TaskCreate"}),
            &ToolContext {
                cwd: home.path().into(),
            },
        )
        .await;
    assert!(!result.is_error, "{}", result.content);
    let saved: Value = serde_json::from_slice(&std::fs::read(&task_file).unwrap()).unwrap();
    assert_eq!(saved["tasks"][1]["id"], "2");
    assert_eq!(saved["tasks"][1]["subject"], "New shared task");
    board.clear();
    tasks.rebind_team(|| Ok(second.into())).unwrap();
    assert!(!root.join("teams/session-12345678").exists());
    board.toggle_expanded();
    assert!(board.visible_tasks(1).unwrap().is_empty());
    tasks.close_team();
    assert!(task_file.is_file());
    let resumed = Tasks::default();
    resumed.configure_team(root, || Ok(first.into())).unwrap();
    resumed.checklist().toggle_expanded();
    let display = resumed.checklist().visible_tasks(2).unwrap();
    assert_eq!(display[0].title, "Keep this task");
    assert_eq!(display[1].title, "New shared task");
    resumed.close_team();
}

#[test]
fn a_session_with_the_same_team_prefix_cannot_claim_another_checklist() {
    let home = noa_code_tools::tempdir().unwrap();
    let root = home.path().join(".claude");
    let first = "aabbccdd-0000-0000-0000-000000000001";
    let second = "aabbccdd-0000-0000-0000-000000000002";
    let tasks = Tasks::default();
    let other = Tasks::default();
    tasks
        .configure_team(root.clone(), || Ok(first.into()))
        .unwrap();
    assert!(
        other
            .configure_team(root.clone(), || Ok(first.into()))
            .is_err()
    );
    assert_eq!(team_config(&root, "aabbccdd")["leadSessionId"], first);
    tasks.close_team();
    let error = other
        .configure_team(root.clone(), || Ok(second.into()))
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    let spawn = other.launch_teammate(spec(), None, |_| panic!("teammate launched"));
    assert!(spawn.is_error);
    assert!(
        spawn
            .content
            .contains("team session storage is unavailable")
    );
    assert!(!root.join("teams/session-aabbccdd").exists());
    assert!(root.join("tasks/session-aabbccdd").is_dir());
}
