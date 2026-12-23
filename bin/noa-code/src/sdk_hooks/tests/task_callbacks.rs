use super::*;

#[test]
fn task_callbacks_ignore_matchers_and_only_creation_can_fail_closed() {
    let hooks = Hooks::parse(&json!({
        "TaskCreated":[{"matcher":"no-match","hookCallbackIds":["create"],"onFailure":"block"}],
        "TaskCompleted":[{"matcher":"no-match","hookCallbackIds":["complete"],"onFailure":"block"}]
    }))
    .unwrap();
    assert!(hooks.task_created[0].matches("any task"));
    assert!(hooks.task_completed[0].matches("any task"));
    assert!(hooks.task_created[0].block_on_failure);
    assert!(!hooks.task_completed[0].block_on_failure);
}

#[tokio::test]
async fn child_task_hooks_use_the_child_scope_and_can_keep_a_task_open() {
    use noa_code_core::{Tool, ToolContext};
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let parent = configured_tool_hooks(
        cwd,
        json!({"hooks":{
            "TaskCreated":[{"hooks":[{"type":"command","command":"cat > shared-created.json"}]}],
            "TaskCompleted":[{"hooks":[{"type":"command","command":"cat > shared-completed.json"}]}]
        }}),
    );
    let parent_profile = json!({"TaskCreated":[{"hooks":[
        {"type":"command","command":"touch parent-created; echo 'parent only' >&2; exit 2"}
    ]}]});
    parent
        .directories
        .replace_agent_hooks(cwd, parent_profile.as_object().unwrap().clone());
    let profile = json!({
        "TaskCreated":[{"matcher":"ignored","hooks":[
            {"type":"command","command":"cat > child-created.json"}
        ]}],
        "TaskCompleted":[{"hooks":[
            {"type":"command","command":"cat > child-completed.json; echo 'review required' >&2; exit 2"}
        ]}]
    });
    let child = parent
        .clone()
        .for_subagent(
            Some("reviewer-id"),
            "reviewer",
            cwd,
            Some(&cwd.join("child.jsonl")),
            false,
            profile.as_object().unwrap().clone(),
        )
        .unwrap();

    let board = crate::task_list::Board::default();
    let tools = board
        .tools(
            false,
            parent.session.rules.clone(),
            parent.session.approve,
            parent.directories.clone(),
            Some("parent".into()),
        )
        .collect::<Vec<_>>();
    let tool = |name| {
        tools
            .iter()
            .find(|tool| tool.spec().name == name)
            .unwrap()
            .as_ref()
    };
    let context = ToolContext {
        cwd: cwd.to_owned(),
    };
    async fn invoke(
        hooks: &ToolHooks,
        tool: &dyn Tool,
        input: Value,
        cx: &ToolContext,
    ) -> ToolOutput {
        let spec = tool.spec();
        let call = ToolInvocation {
            id: "fixture-call",
            spec: &spec,
            input: &input,
            batch_size: 1,
        };
        let prepare = ToolPreparation::default();
        let work = async { (tool.run(input.clone(), cx).await, None) };
        hooks.run(call, &prepare, None, Box::pin(work)).await.0
    }
    let created = invoke(
        &child,
        tool("TaskCreate"),
        json!({
            "subject":"Review the patch","description":"Verify the behavior"
        }),
        &context,
    )
    .await;
    assert!(!created.is_error, "{}", created.content);
    let completion = invoke(
        &child,
        tool("TaskUpdate"),
        json!({
            "taskId":"1","status":"completed"
        }),
        &context,
    )
    .await;
    assert!(completion.is_error, "{}", completion.content);
    assert_eq!(completion.content, "review required");
    let task = tool("TaskGet").run(json!({"taskId":"1"}), &context).await;
    let ToolDisposition::Completed(Some(task)) = task.disposition else {
        panic!("TaskGet must report the task");
    };
    assert_eq!(task["task"]["status"], "pending");

    let payload = |name| {
        let path = cwd.join(name);
        serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap()
    };
    let created = payload("child-created.json");
    assert_eq!(created, payload("shared-created.json"));
    assert_eq!(created["hook_event_name"], "TaskCreated");
    assert_eq!(created["task_subject"], "Review the patch");
    let completed = payload("child-completed.json");
    assert_eq!(completed, payload("shared-completed.json"));
    assert_eq!(completed["hook_event_name"], "TaskCompleted");
    assert_eq!(completed["agent_id"], "reviewer-id");
    assert_eq!(completed["agent_type"], "reviewer");
    assert_eq!(
        completed["transcript_path"],
        cwd.join("child.jsonl").to_str().unwrap()
    );
    assert!(!cwd.join("parent-created").exists());
}
