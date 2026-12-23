use super::*;

#[tokio::test]
async fn file_changes_report_created_replaced_and_unchanged_lines() {
    let workspace = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: workspace.path().canonicalize().unwrap(),
    };
    let write = FileChange::write(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let edit = FileChange::edit(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let created = write
        .run(json!({"path":"added.txt","content":"first\nsecond"}), &cx)
        .await;
    assert!(!created.is_error, "{}", created.content);
    assert_eq!(
        created.line_changes,
        FileLineChanges {
            added: 2,
            removed: 0
        }
    );

    let overwritten = write
        .run(
            json!({"path":"added.txt","content":"first\nreplacement\nextra"}),
            &cx,
        )
        .await;
    assert!(!overwritten.is_error, "{}", overwritten.content);
    assert_eq!(
        overwritten.line_changes,
        FileLineChanges {
            added: 2,
            removed: 1
        }
    );

    std::fs::write(cx.cwd.join("edited.txt"), "top\nold A\nkeep\nold B\nend\n").unwrap();
    let edited = edit.run(json!({"path":"edited.txt","old":"old A\nkeep\nold B\n","new":"new A\nkeep\nnew B\nextra\n"}), &cx).await;
    assert!(!edited.is_error, "{}", edited.content);
    assert_eq!(
        edited.line_changes,
        FileLineChanges {
            added: 3,
            removed: 2
        }
    );

    let same = write
        .run(
            json!({"path":"edited.txt","content":"top\nnew A\nkeep\nnew B\nextra\nend\n"}),
            &cx,
        )
        .await;
    assert!(!same.is_error, "{}", same.content);
    assert_eq!(same.line_changes, FileLineChanges::default());
    let rejected = edit
        .run(
            json!({"path":"edited.txt","old":"missing","new":"text\n"}),
            &cx,
        )
        .await;
    assert!(rejected.is_error);
    assert_eq!(rejected.line_changes, FileLineChanges::default());
}

#[tokio::test]
async fn notebook_edit_counts_cell_sources_across_serialization() {
    let workspace = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: workspace.path().canonicalize().unwrap(),
    };
    let original = json!({"nbformat":4,"nbformat_minor":5,"metadata":{},"cells":[{
        "cell_type":"code","id":"chosen","source":["old\n","keep\n"],
        "execution_count":2,"outputs":[],"metadata":{}
    }]});
    std::fs::write(cx.cwd.join("fixture.ipynb"), original.to_string()).unwrap();
    let notebook = FileChange::notebook(PermissionMode::Full, |_| true, ProtectedPaths::default());
    let result = notebook
        .run(
            json!({
                "notebook_path":"fixture.ipynb","cell_id":"chosen","new_source":"new\nkeep\nextra\n"
            }),
            &cx,
        )
        .await;
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(
        result.line_changes,
        FileLineChanges {
            added: 2,
            removed: 1
        }
    );
}

#[tokio::test]
async fn write_returns_original_text_and_a_line_patch_only_for_readable_overwrites() {
    use noa_code_core::ToolDisposition;

    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let cx = ToolContext { cwd };
    let path = cx.cwd.join("fixture.txt");
    let original = "top\nold A\nkeep\nold B\nend\n";
    let updated = "top\nnew A\nkeep\nnew B\nend\n";
    let tool = FileChange::write(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let run = async |path: &Path, content: &str| {
        let result = tool.run(json!({"path":path,"content":content}), &cx).await;
        assert!(!result.is_error, "{}", result.content);
        let ToolDisposition::Completed(Some(response)) = result.disposition else {
            panic!("Write response missing");
        };
        assert_eq!(response["content"], content);
        assert_eq!(std::fs::read_to_string(path).unwrap(), content);
        response
    };
    let created = run(&path, original).await;
    assert_eq!(created["type"], "create");
    assert_eq!(created["originalFile"], Value::Null);
    assert_eq!(created["structuredPatch"], json!([]));
    let overwrite = run(&path, updated).await;
    assert_eq!(overwrite["type"], "update");
    assert_eq!(overwrite["originalFile"], original);
    assert_eq!(
        overwrite["structuredPatch"],
        json!([{
            "oldStart":1,"oldLines":5,"newStart":1,"newLines":5,
            "lines":[" top","-old A","+new A"," keep","-old B","+new B"," end"],
        }])
    );
    let unchanged = run(&path, updated).await;
    assert_eq!(unchanged["originalFile"], updated);
    assert_eq!(unchanged["structuredPatch"], json!([]));

    let large = cx.cwd.join("large.txt");
    std::fs::write(&large, "a".repeat(10 * 1024 * 1024 + 1)).unwrap();
    let skipped = run(&large, "replacement\n").await;
    assert_eq!(skipped["type"], "update");
    assert_eq!(skipped["originalFile"], Value::Null);
    assert_eq!(skipped["structuredPatch"], json!([]));

    let mut rules = PermissionRules::default();
    let settings = json!({"permissions":{"ask":["Read(./fixture.txt)"]}});
    rules
        .add_settings(&cx.cwd, &cx.cwd, false, settings.as_object().unwrap())
        .unwrap();
    let tool = tool.with_permission_rules(Arc::new(rules));
    let output = crate::with_approval(
        |request| {
            assert!(matches!(
                request,
                ApprovalRequest::Tool { name: "Write", .. }
            ));
            true
        },
        tool.run(json!({"path":path,"content":"allowed write\n"}), &cx),
    )
    .await;
    assert_eq!(output.line_changes, FileLineChanges::default());
    let ToolDisposition::Completed(Some(response)) = output.disposition else {
        panic!("Write response missing: {}", output.content);
    };
    assert_eq!(response["originalFile"], Value::Null);
    assert_eq!(response["structuredPatch"], json!([]));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "allowed write\n");
}

#[tokio::test]
async fn edit_replaces_all_exact_occurrences_only_when_requested() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let cx = ToolContext { cwd };
    let path = cx.cwd.join("fixture.txt");
    let original = "前ここここ後\nここ\nこ こ\n";
    std::fs::write(&path, original).unwrap();
    let tool = FileChange::edit(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let input = json!({"path":"fixture.txt","old":"ここ","new":"$&"});
    let omitted = tool.run(input.clone(), &cx).await;
    assert!(omitted.is_error && omitted.content.contains("occur exactly once"));
    let mut explicit = input;
    explicit["replace_all"] = json!(false);
    let single = tool.run(explicit.clone(), &cx).await;
    assert!(
        single.is_error && single.content.contains("occur exactly once"),
        "{}",
        single.content
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

    explicit["replace_all"] = json!(true);
    let store = crate::checkpoints::FileCheckpoints::temporary(
        None,
        cx.cwd.clone(),
        Arc::default(),
        PermissionMode::Full,
        ProtectedPaths::default(),
    )
    .unwrap();
    let turn = "a0d570a4-cd1e-4dec-94fe-92ec670469f5";
    let checkpoint = store.begin(turn, None).unwrap();
    let changed =
        crate::checkpoints::with_checkpoint(Some(checkpoint), tool.run(explicit.clone(), &cx))
            .await;
    assert!(!changed.is_error, "{}", changed.content);
    let updated = "前$&$&後\n$&\nこ こ\n";
    assert_eq!(std::fs::read_to_string(&path).unwrap(), updated);
    explicit["new"] = json!("new");
    assert!(tool.run(explicit.clone(), &cx).await.is_error);
    explicit["old"] = json!("");
    assert!(tool.run(explicit, &cx).await.is_error);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), updated);
    let restore = store.changes_since(turn, &[turn.into()]).unwrap();
    assert_eq!(store.restore(restore).unwrap().files, 1);
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
}
