use super::*;

#[tokio::test]
async fn a_successful_workspace_write_publishes_diff_activity_for_the_attachment() {
    let directory = noa_code_tools::tempdir().unwrap();
    let cwd = directory.path().join("checkout");
    let run = directory.path().join("run");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::create_dir(&run).unwrap();
    let init = crate::worktree::git(&cwd)
        .args(["init", "-q"])
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    let rules = Arc::new(noa_code_tools::PermissionRules::default());
    let workspace = Arc::new(review::comparison::Workspace::new(
        cwd.clone(),
        Some(&rules),
    ));
    let mut terminal = Terminal::new(false, false, true, None);
    terminal.diff_workspace = Some((workspace.clone(), rules));
    terminal.goal_worker_input = Some(run.join("input"));

    let tools = noa_code_tools::default_tools(
        noa_code_tools::PermissionMode::WorkspaceWrite,
        |_| false,
        Default::default(),
    );
    let write = tools
        .iter()
        .find(|tool| tool.spec().name == "write")
        .expect("default write tool");
    let output = write
        .run(
            json!({"path":"updated.txt","content":"new text\n"}),
            &noa_code_core::ToolContext { cwd },
        )
        .await;
    assert!(!output.is_error, "{}", output.content);
    let request = run.join(review::attached::REQUEST_PIPE);
    assert!(!review::attached::workspace_edited(&request));
    terminal.on_tool_result("write", &output);
    assert!(workspace.has_edits());
    assert!(review::attached::workspace_edited(&request));
    terminal.reset_conversation();
    assert!(!review::attached::workspace_edited(&request));
}

#[tokio::test]
async fn live_worker_diff_sources_preserve_native_edits_by_user_turn() {
    let directory = noa_code_tools::tempdir().unwrap();
    let cwd = directory.path().join("checkout");
    let run = directory.path().join("run");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::create_dir(&run).unwrap();
    let init = crate::worktree::git(&cwd)
        .args(["init", "-q"])
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    let path = cwd.join("edited.txt");
    std::fs::write(&path, "initial\r\n").unwrap();
    let rules = Arc::new(noa_code_tools::PermissionRules::default());
    let workspace = Arc::new(review::comparison::Workspace::new(
        cwd.clone(),
        Some(&rules),
    ));
    let mut terminal = Terminal::new(false, false, true, None);
    terminal.diff_workspace = Some((workspace.clone(), rules.clone()));
    let worker =
        review::attached::Worker::start(&run.join("input"), workspace.clone(), rules).unwrap();
    let tools = noa_code_tools::default_tools(
        noa_code_tools::PermissionMode::WorkspaceWrite,
        |_| false,
        Default::default(),
    );
    let edit = tools
        .iter()
        .find(|tool| tool.spec().name == "edit")
        .unwrap();
    let context = noa_code_core::ToolContext { cwd };
    terminal.on_user_input(&Message {
        role: noa_code_core::Role::User,
        blocks: vec![Block::Text("First edit".into())],
    });
    for (from, to) in [("initial", "intermediate"), ("intermediate", "first turn")] {
        let output = edit
            .run(json!({"path":"edited.txt","old":from,"new":to}), &context)
            .await;
        assert!(!output.is_error, "{}", output.content);
        terminal.on_tool_result("edit", &output);
    }
    terminal.on_user_input(&Message {
        role: noa_code_core::Role::User,
        blocks: vec![Block::Text("Another edit".into())],
    });
    std::fs::write(&path, "shell version\r\n").unwrap();
    let output = edit
        .run(
            json!({"path":"edited.txt","old":"shell version","new":"second turn"}),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.content);
    terminal.on_tool_result("edit", &output);

    let request = run.join(review::attached::REQUEST_PIPE);
    let first = review::attached::view(&request, 0, 1).await;
    assert_eq!(first.turns, [1, 2]);
    let first = first.snapshot.unwrap().unwrap();
    assert_eq!(first.title, "T1 · Turn edits");
    assert!(
        first.patch.contains("-initial\r\n+first turn\r\n"),
        "{}",
        first.patch
    );
    assert!(!first.patch.contains("intermediate"), "{}", first.patch);
    let second = review::attached::view(&request, 0, 2)
        .await
        .snapshot
        .unwrap()
        .unwrap();
    assert!(
        second.patch.contains("-shell version\r\n+second turn\r\n"),
        "{}",
        second.patch
    );
    let current = review::attached::view(&request, 0, 0)
        .await
        .snapshot
        .unwrap()
        .unwrap();
    assert!(
        current.patch.contains("+second turn\r\n"),
        "{}",
        current.patch
    );
    workspace.reset(None);
    let reset = review::attached::view(&request, 0, 0).await;
    assert!(reset.turns.is_empty());
    drop(worker);
}
