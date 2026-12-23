use std::sync::Arc;
use std::sync::atomic::Ordering;

use noa_code_core::ToolOutput;
use noa_code_tools::{ApprovalCountdown, ApprovalRequest};
use serde_json::{Value, json};

use super::*;
use crate::tui;
use crate::tui::permission_notifications::PermissionNotifications;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_change_approvals_run_on_the_parent_broker() {
    let path = std::env::temp_dir().join(crate::managed_sessions::random_session_id().unwrap());
    std::fs::create_dir(&path).unwrap();
    let target = path.join("protected.txt");
    let tool = noa_code_tools::default_tools(
        PermissionMode::WorkspaceWrite,
        |_| panic!("a background tool used the interactive callback directly"),
        ProtectedPaths::new(&path, &["protected.txt".into()]),
    )
    .into_iter()
    .find(|tool| tool.spec().name == "write")
    .unwrap();
    let tasks = Tasks::default();
    let cwd = path.clone();
    assert!(
        !tasks
            .launch(spec(), |_| Box::pin(async move {
                tool.run(
                    json!({"path":"protected.txt","content":"approved"}),
                    &ToolContext { cwd },
                )
                .await
            }))
            .is_error
    );
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), tasks.serve(
        |request| matches!(request, ApprovalRequest::ProtectedPath(path) if path.ends_with("protected.txt")),
        true,
        false,
        tasks.wait_for_report(),
    )).await;
    let contents = std::fs::read_to_string(target);
    std::fs::remove_dir_all(&path).unwrap();
    assert!(result.unwrap());
    assert_eq!(contents.unwrap(), "approved");
}

fn launch_teammate_with_a_protected_write(cwd: &std::path::Path) -> Tasks {
    let tasks = Tasks::default();
    tasks
        .configure_team(cwd.join(".claude"), || {
            Ok("12345678-0000-0000-0000-000000000001".into())
        })
        .unwrap();
    let tool = noa_code_tools::default_tools(
        PermissionMode::WorkspaceWrite,
        |_| panic!("the teammate bypassed the approval broker"),
        ProtectedPaths::new(cwd, &["protected.txt".into()]),
    )
    .into_iter()
    .find(|tool| tool.spec().name == "write")
    .unwrap();
    let cwd = cwd.to_owned();
    assert!(
        !tasks
            .launch_teammate(spec(), None, |_| Box::pin(async move {
                tool.run(
                    json!({"path":"protected.txt","content":"approved"}),
                    &ToolContext { cwd },
                )
                .await
            }))
            .is_error
    );
    tasks
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn teammate_permission_request_is_saved_before_the_lead_can_approve() {
    let work = noa_code_tools::tempdir().unwrap();
    let inbox = work
        .path()
        .join(".claude/teams/session-12345678/inboxes/team-lead.json");
    let protected = work.path().join("protected.txt");
    let tasks = launch_teammate_with_a_protected_write(work.path());
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tasks.0.permission.notified(),
    )
    .await
    .unwrap();
    let before_approval = std::fs::read(&inbox);
    let already_written = protected.exists();
    tasks.service_approvals(
        |request| matches!(request, ApprovalRequest::ProtectedPath(path) if path.ends_with("protected.txt")),
        true,
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(5), tasks.wait_for_report())
            .await
            .unwrap()
    );
    let saved: Value = serde_json::from_slice(&before_approval.unwrap()).unwrap();
    let request: Value = serde_json::from_str(saved[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(saved[0]["from"], "worker");
    assert_eq!(saved[0]["read"], false);
    assert_eq!(request["type"], "permission_request");
    assert_eq!(request["kind"], "protected_path");
    assert!(!saved[0]["text"].as_str().unwrap().contains("protected.txt"));
    assert!(!already_written);
    assert_eq!(std::fs::read_to_string(protected).unwrap(), "approved");
    let saved: Value = serde_json::from_slice(&std::fs::read(&inbox).unwrap()).unwrap();
    assert_eq!(saved[0]["read"], true);
    tasks.close_team();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn teammate_permission_request_mailbox_failure_blocks_the_tool_without_prompting() {
    let work = noa_code_tools::tempdir().unwrap();
    let inbox = work
        .path()
        .join(".claude/teams/session-12345678/inboxes/team-lead.json");
    std::fs::create_dir_all(&inbox).unwrap();
    let tasks = launch_teammate_with_a_protected_write(work.path());
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tasks.serve(
                |_| panic!("a failed mailbox write reached the approval prompt"),
                true,
                false,
                tasks.wait_for_report(),
            ),
        )
        .await
        .unwrap()
    );
    assert!(!work.path().join("protected.txt").exists());
    assert!(tasks.notifications().join("\n").contains(
        "The permission request could not be delivered to the team lead (mailbox write failed)"
    ));
    tasks.close_team();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_a_teammate_withdraws_its_saved_permission_request() {
    let work = noa_code_tools::tempdir().unwrap();
    let inbox = work
        .path()
        .join(".claude/teams/session-12345678/inboxes/team-lead.json");
    let tasks = launch_teammate_with_a_protected_write(work.path());
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tasks.0.permission.notified(),
    )
    .await
    .unwrap();
    tasks.stop("worker").unwrap();
    tasks.cancel_and_wait().await;
    tasks.service_approvals(
        |_| panic!("a withdrawn request reached the approval prompt"),
        true,
    );
    assert!(!work.path().join("protected.txt").exists());
    let saved: Value = serde_json::from_slice(&std::fs::read(&inbox).unwrap()).unwrap();
    assert_eq!(saved[0]["read"], true);
    tasks.close_team();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_background_permission_notifies_before_the_approval_is_displayed() {
    let work = noa_code_tools::tempdir().unwrap();
    let cwd = work.path();
    let mut directories = crate::settings::DirectorySettings::default();
    directories.configure_hooks(
        json!({"hooks":{"Notification":[{"matcher":"permission_prompt","hooks":[
            {"type":"command","command":"true"}
        ]}]}})
        .as_object()
        .unwrap(),
        true,
        cwd,
    );
    directories
        .start_session(None, Some("background"), false, false)
        .unwrap();
    let (observed, mut events) = tokio::sync::mpsc::unbounded_channel();
    directories.set_observer_callback_input(observed);
    let notices = Arc::new(PermissionNotifications::new(
        directories,
        cwd.to_owned(),
        tui::notification_channel::NotificationChannel::None,
    ));
    let tasks = Tasks::default();
    tasks.configure_permission_notifications(&notices);
    let output = tasks.launch(spec(), |_| {
        Box::pin(async {
            let approved = noa_code_tools::request_approval(
                |_| panic!("the background task bypassed the approval queue"),
                ApprovalRequest::Tool {
                    name: "Write",
                    target: "private input",
                },
            );
            assert!(approved);
            ToolOutput::ok("Approved")
        })
    });
    assert!(!output.is_error);
    let notice = tokio::time::timeout(std::time::Duration::from_secs(10), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(notice["notification_type"], "permission_prompt");
    assert_eq!(notice["session_id"], "background");
    assert!(!notice.to_string().contains("private input"));
    assert_eq!(tasks.0.data.lock().unwrap().approvals.len(), 1);
    tasks.service_approvals(
        |_| {
            assert!(tui::permission_notifications::queued());
            true
        },
        true,
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(3), tasks.wait_for_report())
            .await
            .unwrap()
    );
    assert!(events.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timed_tool_approval_reports_the_parents_timeout_to_the_worker() {
    let tasks = Tasks::default();
    assert!(
        !tasks
            .launch(spec(), |_| Box::pin(async {
                let timed_out = Arc::default();
                let approved = noa_code_tools::request_approval(
                    |_| panic!("the worker bypassed the approval queue"),
                    ApprovalRequest::TimedTool {
                        target: "Bash fixture",
                        timed_out: &timed_out,
                        countdown: ApprovalCountdown::CriticalRemoval,
                    },
                );
                assert!(!approved);
                assert!(timed_out.load(Ordering::Relaxed));
                ToolOutput::ok("Parent approval elapsed")
            }))
            .is_error
    );
    let done = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tasks.serve(
            |request| {
                let ApprovalRequest::TimedTool {
                    target,
                    timed_out,
                    countdown,
                } = request
                else {
                    panic!("expected a timed approval");
                };
                assert_eq!(target, "Bash fixture");
                assert_eq!(countdown, ApprovalCountdown::CriticalRemoval);
                timed_out.store(true, Ordering::Relaxed);
                false
            },
            true,
            false,
            tasks.wait_for_report(),
        ),
    )
    .await
    .unwrap();
    assert!(done);
    assert!(
        tasks
            .command(Command::Show("worker"))
            .contains("Parent approval elapsed")
    );
}
