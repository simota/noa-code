use super::*;

#[tokio::test]
async fn perforce_protects_files_without_owner_write_access_for_every_change_tool() {
    let workspace = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: workspace.path().canonicalize().unwrap(),
    };
    let mut rules = PermissionRules::default();
    rules.set_perforce_mode(true);
    let rules = Arc::new(rules);
    let notebook = r#"{"nbformat":4,"nbformat_minor":4,"metadata":{},"cells":[{"cell_type":"markdown","source":"before"}]}"#;
    for (kind, path, input, before) in [
        (
            ChangeKind::Edit,
            "edit.txt",
            json!({"path":"edit.txt","old":"before","new":"after"}),
            "before",
        ),
        (
            ChangeKind::Write,
            "write.txt",
            json!({"path":"write.txt","content":"after"}),
            "before",
        ),
        (
            ChangeKind::Notebook,
            "notebook.ipynb",
            json!({"notebook_path":"notebook.ipynb","cell_id":"cell-0","new_source":"after"}),
            notebook,
        ),
    ] {
        let tool = FileChange::new(
            PermissionMode::Full,
            |_| false,
            ProtectedPaths::default(),
            kind,
        )
        .with_permission_rules(rules.clone());
        let path = cx.cwd.join(path);
        std::fs::write(&path, before).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o464)).unwrap();
        let result =
            crate::with_read_state(Some(ReadState::default()), tool.run(input.clone(), &cx)).await;
        assert!(
            result.is_error && result.content.contains("p4 edit"),
            "{}",
            result.content
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o464
        );

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let result = tool.run(input, &cx).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(std::fs::read_to_string(&path).unwrap().contains("after"));
    }
}

#[tokio::test]
async fn protected_path_approval_cannot_authorize_a_different_file() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let protected = cwd.join("protected.txt");
    let other = cwd.join("other.txt");
    std::fs::write(&protected, "before").unwrap();
    let rules = PermissionRules::default();
    rules
        .set_mode(Some(crate::ClaudePermissionMode::Manual))
        .unwrap();
    let cx = ToolContext { cwd };
    let write = FileChange::write(
        PermissionMode::WorkspaceWrite,
        |_| panic!("approval belongs to the active permission prompt"),
        ProtectedPaths::new(&cx.cwd, &["protected.txt".into()]),
    )
    .with_permission_rules(Arc::new(rules));
    let requested = json!({"path":protected,"content":"original"});
    let expected = protected.clone();
    let replacement = json!({"path":other,"content":"changed"});
    let result = crate::with_permission_prompt(
        move |request, _, _| {
            assert!(matches!(request, ApprovalRequest::ProtectedPath(path) if path == expected));
            let replacement = replacement.clone();
            Box::pin(async move {
                Ok(Some(crate::PermissionReplacement {
                    input: replacement,
                    from_hook: false,
                }))
            })
        },
        write.run(requested.clone(), &cx),
    )
    .await;
    assert!(result.is_error);
    assert_eq!(std::fs::read_to_string(&protected).unwrap(), "before");
    assert!(!other.exists());

    let expected = protected.clone();
    let result = crate::with_permission_prompt(
        move |request, input, _| {
            assert!(matches!(request, ApprovalRequest::ProtectedPath(path) if path == expected));
            let mut revised = input.clone();
            revised["content"] = json!("approved");
            Box::pin(async move {
                Ok(Some(crate::PermissionReplacement {
                    input: revised,
                    from_hook: false,
                }))
            })
        },
        write.run(requested, &cx),
    )
    .await;
    assert!(!result.is_error, "{result:?}");
    assert_eq!(std::fs::read_to_string(&protected).unwrap(), "approved");
}

#[tokio::test]
async fn worktree_file_changes_reject_external_targets_in_bypass_mode() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let worktree = root.join("worktree");
    std::fs::create_dir(&worktree).unwrap();
    std::fs::write(root.join("original"), "untouched").unwrap();
    std::os::unix::fs::symlink(root.join("original"), worktree.join("alias")).unwrap();
    let mut rules = PermissionRules::default();
    rules.restrict_worktree(worktree.clone());
    rules.add_directory(&worktree, &root).unwrap();
    rules
        .set_mode(Some(crate::ClaudePermissionMode::BypassPermissions))
        .unwrap();
    let tool = FileChange::write(
        PermissionMode::Full,
        |_| panic!("the worktree boundary cannot be overridden"),
        ProtectedPaths::default(),
    )
    .with_permission_rules(Arc::new(rules));
    let context = ToolContext {
        cwd: worktree.clone(),
    };
    for path in ["../original", "alias"] {
        assert!(
            tool.run(json!({"path":path,"content":"changed"}), &context)
                .await
                .is_error
        );
    }
    assert_eq!(
        std::fs::read_to_string(root.join("original")).unwrap(),
        "untouched"
    );
    assert!(
        !tool
            .run(json!({"path":"local","content":"changed"}), &context)
            .await
            .is_error
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("local")).unwrap(),
        "changed"
    );
}

#[tokio::test]
async fn workspace_write_and_edit_reject_ambiguous_matches_and_outside_paths() {
    let directory = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: directory.path().to_path_buf(),
    };
    let write = FileChange::write(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
    );
    let edit = FileChange::edit(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
    );
    let file = directory.path().join("note");
    assert!(
        !write
            .run(json!({"path": "note", "content": "日本 語 語"}), &cx)
            .await
            .is_error
    );
    assert!(
        edit.run(json!({"path": "note", "old": "語", "new": "x"}), &cx)
            .await
            .is_error
    );
    assert!(
        !edit
            .run(json!({"path": "note", "old": "日本", "new": "日本語"}), &cx)
            .await
            .is_error
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), "日本語 語 語");
    assert!(
        write
            .run(
                json!({"path": outside.path().join("note"), "content": "no"}),
                &cx
            )
            .await
            .is_error
    );
    assert!(!outside.path().join("note").exists());
}

#[tokio::test]
async fn new_files_follow_the_umask_and_replaced_files_keep_their_mode() {
    let directory = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: directory.path().to_path_buf(),
    };
    let write = FileChange::write(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let mode = |name: &str| {
        std::fs::metadata(directory.path().join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    std::fs::write(directory.path().join("plain"), "").unwrap();
    let output = write
        .run(json!({"path": "created", "content": "x"}), &cx)
        .await;
    assert!(!output.is_error, "{output:?}");
    assert_eq!(mode("created"), mode("plain"));
    std::fs::set_permissions(
        directory.path().join("plain"),
        std::fs::Permissions::from_mode(0o751),
    )
    .unwrap();
    let output = write
        .run(json!({"path": "plain", "content": "y"}), &cx)
        .await;
    assert!(!output.is_error, "{output:?}");
    assert_eq!(mode("plain"), 0o751);
}

#[tokio::test]
async fn guarded_file_edits_require_approval_in_full_mode() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path().canonicalize().unwrap();
    let cx = ToolContext { cwd: cwd.clone() };
    let policy = ProtectedPaths::new(&cwd, &["Cargo.lock".into()]);
    let denied = FileChange::write(PermissionMode::Full, |_| false, policy.clone());
    let approved = FileChange::write(
        PermissionMode::Full,
        |request| matches!(request, ApprovalRequest::ProtectedPath(path) if path.ends_with("Cargo.lock")),
        policy,
    );
    let input = json!({"path":"Cargo.lock", "content":"changed"});
    assert!(denied.run(input.clone(), &cx).await.is_error);
    assert!(!cwd.join("Cargo.lock").exists());
    assert!(!approved.run(input, &cx).await.is_error);
    assert_eq!(
        std::fs::read_to_string(cwd.join("Cargo.lock")).unwrap(),
        "changed"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_write_rejects_escape_through_a_symlink() {
    let directory = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), directory.path().join("elsewhere")).unwrap();
    let cx = ToolContext {
        cwd: directory.path().to_path_buf(),
    };
    let result = FileChange::write(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
    )
    .run(json!({"path": "elsewhere/new", "content": "no"}), &cx)
    .await;
    assert!(result.is_error);
    assert!(!outside.path().join("new").exists());
}
