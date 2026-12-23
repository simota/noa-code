use std::path::Path;
use std::sync::Arc;

use noa_code_core::{ToolContext, ToolDisposition, ToolOutput};
use noa_code_tools::PermissionRules;
use serde_json::{Value, json};

use super::changes::{reserve_task, save_new_task, saved_tasks};
use super::*;
use crate::settings::DirectorySettings;

fn response(board: &Board, op: Operation, input: Value) -> Value {
    let output = board.execute(op, &input);
    assert!(!output.is_error, "{}", output.content);
    let ToolDisposition::Completed(Some(value)) = output.disposition else {
        panic!("missing structured task list output");
    };
    value
}

fn create(board: &Board, subject: &str) -> Value {
    response(
        board,
        Operation::Create,
        json!({"subject":subject,"description":format!("{subject} details")}),
    )
}

async fn teammate_update(board: &Board, workspace: &Path, name: &str, input: Value) -> ToolOutput {
    use crate::background_tasks::{CHILD_SHELL, Spawn, Tasks};

    let tasks = Tasks::default();
    let id = crate::managed_sessions::random_session_id().unwrap();
    let started = tasks.launch_teammate(
        Spawn {
            id: id.clone(),
            description: "Claim a shared task".into(),
            name: Some(name.into()),
            agent_type: "general-purpose".into(),
            ancestors: Vec::new(),
            depth: 1,
            limit: Some(1),
            transcript: None,
            skill: None,
        },
        None,
        |job| {
            Box::pin(async move {
                job.interrupt.until(std::future::pending::<()>()).await;
                ToolOutput::ok("")
            })
        },
    );
    assert!(!started.is_error, "{}", started.content);
    let job = tasks.matching(&id, &[]).pop().unwrap();
    let scope = tasks.child_shell_scope(&id, Some(&job));
    let tool = board
        .tools(
            false,
            Arc::new(PermissionRules::default()),
            |_| false,
            DirectorySettings::default(),
            None,
        )
        .find(|tool| tool.spec().name == "TaskUpdate")
        .unwrap();
    let context = ToolContext {
        cwd: workspace.to_owned(),
    };
    let output = CHILD_SHELL
        .scope(scope.owner(), tool.run(input, &context))
        .await;
    tasks.cancel_and_wait().await;
    output
}

#[tokio::test]
async fn a_stale_teammate_claim_cannot_overwrite_a_shared_task_owner() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let path = workspace.path().canonicalize().unwrap();
    let first = Board::default();
    first.bind_team(&path).unwrap();
    let second = Board::default();
    second.bind_team(&path).unwrap();
    create(&first, "Compile");
    assert!(response(&first, Operation::List, json!({}))["tasks"][0]["owner"].is_null());
    assert!(response(&second, Operation::List, json!({}))["tasks"][0]["owner"].is_null());

    let alice = teammate_update(
        &first,
        &path,
        "alice",
        json!({"taskId":"1","owner":"alice","status":"in_progress"}),
    )
    .await;
    assert!(!alice.is_error, "{}", alice.content);
    let bob = teammate_update(
        &second,
        &path,
        "bob",
        json!({"taskId":"1","owner":"bob","subject":"Rewrite"}),
    )
    .await;
    assert!(bob.is_error, "{}", bob.content);
    assert!(bob.content.contains("already assigned to alice"));
    let bob = teammate_update(
        &second,
        &path,
        "bob",
        json!({"taskId":"1","status":"in_progress"}),
    )
    .await;
    assert!(bob.is_error, "{}", bob.content);
    assert!(bob.content.contains("already assigned to alice"));
    assert_eq!(
        response(&second, Operation::List, json!({}))["tasks"][0],
        json!({"id":"1","subject":"Compile","status":"in_progress","owner":"alice","blockedBy":[]})
    );
    let repeated = teammate_update(
        &first,
        &path,
        "alice",
        json!({"taskId":"1","status":"in_progress"}),
    )
    .await;
    assert!(!repeated.is_error, "{}", repeated.content);
}

#[tokio::test]
async fn a_teammate_can_start_an_unblocked_task_and_a_lead_can_assign_a_blocked_task() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let path = workspace.path().canonicalize().unwrap();
    let board = Board::default();
    board.bind_team(&path).unwrap();
    create(&board, "Compile");
    create(&board, "Publish");
    create(&board, "Package");
    response(
        &board,
        Operation::Update,
        json!({"taskId":"2","addBlockedBy":["1"]}),
    );

    let blocked = teammate_update(
        &board,
        &path,
        "alice",
        json!({"taskId":"2","status":"in_progress"}),
    )
    .await;
    assert!(blocked.is_error, "{}", blocked.content);
    assert!(blocked.content.contains("blocked by task #1"));
    assert_eq!(
        response(&board, Operation::List, json!({}))["tasks"][1],
        json!({"id":"2","subject":"Publish","status":"pending","blockedBy":["1"]})
    );
    let blocked = teammate_update(
        &board,
        &path,
        "alice",
        json!({"taskId":"3","owner":"alice","addBlockedBy":["1"]}),
    )
    .await;
    assert!(blocked.is_error, "{}", blocked.content);
    assert!(blocked.content.contains("blocked by task #1"));
    assert_eq!(
        response(&board, Operation::List, json!({}))["tasks"][2],
        json!({"id":"3","subject":"Package","status":"pending","blockedBy":[]})
    );
    let start = teammate_update(
        &board,
        &path,
        "alice",
        json!({"taskId":"1","status":"in_progress"}),
    )
    .await;
    assert!(!start.is_error, "{}", start.content);
    let rows = response(&board, Operation::List, json!({}));
    assert_eq!(rows["tasks"][0]["owner"], "alice");
    response(
        &board,
        Operation::Update,
        json!({"taskId":"2","owner":"bob"}),
    );
    let rows = response(&board, Operation::List, json!({}));
    assert_eq!(rows["tasks"][1]["owner"], "bob");
    assert_eq!(rows["tasks"][1]["blockedBy"], json!(["1"]));

    response(
        &board,
        Operation::Update,
        json!({"taskId":"3","status":"in_progress"}),
    );
    let adopted = teammate_update(
        &board,
        &path,
        "alice",
        json!({"taskId":"3","owner":"alice"}),
    )
    .await;
    assert!(!adopted.is_error, "{}", adopted.content);
    assert_eq!(
        response(&board, Operation::List, json!({}))["tasks"][2]["owner"],
        "alice"
    );
}

#[tokio::test]
async fn a_teammate_reports_contention_when_another_writer_holds_the_board_lock() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let path = workspace.path().canonicalize().unwrap();
    let board = Board::default();
    board.bind_team(&path).unwrap();
    create(&board, "Compile");
    let lock = crate::settings::lock_personal_file(&path.join(".noa-code-settings.lock")).unwrap();
    let input = json!({"taskId":"1","owner":"alice"});
    let blocked = teammate_update(&board, &path, "alice", input.clone()).await;
    assert!(blocked.is_error);
    assert!(blocked.content.contains("shared task list is busy"));
    assert!(response(&board, Operation::List, json!({}))["tasks"][0]["owner"].is_null());
    drop(lock);
    let claimed = teammate_update(&board, &path, "alice", input).await;
    assert!(!claimed.is_error, "{}", claimed.content);
    assert_eq!(
        response(&board, Operation::List, json!({}))["tasks"][0]["owner"],
        "alice"
    );
}

#[test]
fn completing_and_deleting_a_blocker_updates_the_other_task() {
    let board = Board::default();
    assert_eq!(create(&board, "Compile")["task"]["id"], "1");
    assert_eq!(create(&board, "Publish")["task"]["id"], "2");
    let change = response(
        &board,
        Operation::Update,
        json!({
            "taskId":"2","addBlockedBy":["1","1"],"owner":"builder"
        }),
    );
    assert_eq!(change["updatedFields"], json!(["owner", "blockedBy"]));
    let blocker = response(&board, Operation::Get, json!({"taskId":"1"}));
    assert_eq!(blocker["task"]["blocks"], json!(["2"]));
    assert_eq!(
        response(&board, Operation::List, json!({}))["tasks"][1]["blockedBy"],
        json!(["1"])
    );
    let change = response(
        &board,
        Operation::Update,
        json!({"taskId":"1","status":"completed"}),
    );
    assert_eq!(
        change["statusChange"],
        json!({"from":"pending","to":"completed"})
    );
    assert_eq!(
        response(&board, Operation::List, json!({}))["tasks"][1],
        json!({"id":"2","subject":"Publish","status":"pending","owner":"builder","blockedBy":[]})
    );
    response(
        &board,
        Operation::Update,
        json!({"taskId":"1","status":"deleted"}),
    );
    assert_eq!(
        response(&board, Operation::Get, json!({"taskId":"1"})),
        json!({"task":null})
    );
    assert_eq!(
        response(&board, Operation::Get, json!({"taskId":"2"}))["task"]["blockedBy"],
        json!([])
    );
    assert_eq!(create(&board, "Verify")["task"]["id"], "3");
}

#[test]
fn an_invalid_dependency_leaves_both_tasks_unchanged() {
    let board = Board::default();
    create(&board, "Compile");
    create(&board, "Publish");
    let before = board.snapshot();
    let result = board.execute(
        Operation::Update,
        &json!({
            "taskId":"1","status":"completed","addBlocks":["2","123"]
        }),
    );
    assert!(result.is_error);
    assert_eq!(board.snapshot(), before);
}

#[test]
fn a_completion_approved_for_an_older_task_cannot_overwrite_a_concurrent_update() {
    let board = Board::default();
    create(&board, "Compile");
    let input = json!({"taskId":"1","status":"completed","subject":"Build"});
    let (before, preview) = board.prepare_completion(&input).unwrap().unwrap();
    assert_eq!(preview["subject"], "Build");
    assert_eq!(board.snapshot()["tasks"][0]["status"], "pending");
    response(
        &board,
        Operation::Update,
        json!({"taskId":"1","owner":"builder"}),
    );
    let rejected = board.commit_completion(&input, &before);
    assert!(rejected.is_error);
    let snapshot = board.snapshot();
    assert_eq!(snapshot["tasks"][0]["owner"], "builder");
    assert_eq!(snapshot["tasks"][0]["status"], "pending");
    assert_eq!(snapshot["tasks"][0]["subject"], "Compile");
}

#[test]
fn task_ids_reserved_for_hooks_stay_unique_when_committed_out_of_order() {
    let board = Board::default();
    let task = board
        .update(|board| reserve_task(board, &json!({"subject":"First","description":"One"})))
        .unwrap();
    assert_eq!(
        response(&board, Operation::List, json!({})),
        json!({"tasks":[]})
    );
    assert_eq!(create(&board, "Second")["task"]["id"], "2");
    board
        .update(|board| {
            let rows = saved_tasks(board)?.to_vec();
            save_new_task(board, rows, task)
        })
        .unwrap();
    let rows = response(&board, Operation::List, json!({}));
    assert_eq!(rows["tasks"][0]["id"], "1");
    assert_eq!(rows["tasks"][1]["id"], "2");
}

#[test]
fn a_corrupt_saved_row_cannot_interrupt_task_deletion() {
    let board = Board::default();
    create(&board, "Compile");
    let mut saved = board.snapshot();
    saved
        .get_mut("tasks")
        .unwrap()
        .as_array_mut()
        .unwrap()
        .push(json!(11));
    board.restore(saved.clone());
    let result = board.execute(Operation::Update, &json!({"taskId":"1","status":"deleted"}));
    assert!(result.is_error);
    assert_eq!(board.snapshot(), saved);
}

#[test]
fn replacing_legacy_todos_returns_both_lists() {
    let board = Board::default();
    let todo = json!({"content":"Compile","activeForm":"Compiling","status":"pending"});
    let prior = response(&board, Operation::Todo, json!({"todos":[todo]}));
    assert_eq!(prior, json!({"oldTodos":[],"newTodos":[todo]}));
    let clear = response(&board, Operation::Todo, json!({"todos":[]}));
    assert_eq!(clear, json!({"oldTodos":[todo],"newTodos":[]}));
}

#[test]
fn an_empty_checklist_cannot_restore_or_toggle_an_expanded_view() {
    let board = Board::default();
    board.restore_expanded(true);
    assert!(!board.expanded());
    board.toggle_expanded();
    assert!(!board.expanded());
    create(&board, "Compile");
    assert!(board.visible_tasks(5).unwrap().is_empty());
    board.restore_expanded(true);
    assert_eq!(board.visible_tasks(5).unwrap()[0].title, "Compile");
    response(
        &board,
        Operation::Update,
        json!({"taskId":"1","status":"deleted"}),
    );
    assert!(board.visible_tasks(5).unwrap().is_empty());
    assert!(!board.expanded());
}

#[test]
fn default_availability_follows_the_claude_model_generation() {
    assert!(supported_model("claude-sonnet-4-6[1m]"));
    assert!(supported_model("claude-haiku-4-5-20251001"));
    assert!(!supported_model("claude-opus-4-8"));
    assert!(!supported_model("my-gateway-model"));
}
