use super::*;

#[tokio::test]
async fn stale_exact_edits_warn_and_keep_a_blind_write_blocked_until_a_reread() {
    use noa_code_core::ToolDisposition;

    let workspace = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: workspace.path().canonicalize().unwrap(),
    };
    let reader = crate::Read::default();
    let edit = FileChange::edit(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let write = FileChange::write(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let path = cx.cwd.join("fixture.txt");
    for (replace_all, external, edited) in [
        (false, "external\nold\n", "external\nnew\n"),
        (true, "external\nold\nold\n", "external\nnew\nnew\n"),
    ] {
        std::fs::write(&path, "old\n").unwrap();
        let state = ReadState::default();
        state.set_implicit_reads(true);
        state.set_read_tool_available(true);
        crate::with_read_state(Some(state), async {
            let read = reader.run(json!({"path":path}), &cx).await;
            assert_eq!(read.content, "1\told\n");
            std::fs::write(&path, external).unwrap();
            let output = edit
                .run(
                    json!({"path":path,"old":"old","new":"new","replace_all":replace_all}),
                    &cx,
                )
                .await;
            let ToolDisposition::Completed(Some(data)) = output.disposition else {
                panic!("Edit rejected an exact match: {}", output.content);
            };
            assert_eq!(data["originalFile"], external);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
            assert!(output.content.contains("Re-read it"), "{}", output.content);

            let input = json!({"path":path,"content":"replacement\n"});
            let blocked = write.run(input.clone(), &cx).await;
            assert!(
                blocked.is_error && blocked.content.contains("File changed since it was read"),
                "{}",
                blocked.content
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);

            assert!(!reader.run(json!({"path":path}), &cx).await.is_error);
            let written = write.run(input, &cx).await;
            assert!(!written.is_error, "{}", written.content);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "replacement\n");
        })
        .await;
    }
}

#[tokio::test]
async fn stale_edits_with_missing_or_ambiguous_matches_request_another_read() {
    let workspace = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: workspace.path().canonicalize().unwrap(),
    };
    let reader = crate::Read::default();
    let edit = FileChange::edit(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let path = cx.cwd.join("fixture.txt");
    let input = json!({"path":path,"old":"old","new":"new"});
    for external in ["external\nremoved\n", "external\nold\nold\n"] {
        std::fs::write(&path, "old\n").unwrap();
        let state = ReadState::default();
        state.set_implicit_reads(true);
        state.set_read_tool_available(true);
        crate::with_read_state(Some(state), async {
            assert!(!reader.run(json!({"path":path}), &cx).await.is_error);
            std::fs::write(&path, external).unwrap();
            let refused = edit.run(input.clone(), &cx).await;
            assert!(
                refused.is_error && refused.content.contains("Read it again"),
                "{}",
                refused.content
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), external);

            assert!(!reader.run(json!({"path":path}), &cx).await.is_error);
            let refused = edit.run(input.clone(), &cx).await;
            assert!(
                refused.is_error && !refused.content.contains("Read it again"),
                "{}",
                refused.content
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), external);
        })
        .await;
    }
}

#[tokio::test]
async fn write_honors_read_denials_without_an_active_read_history() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let path = cwd.join("blocked.txt");
    std::fs::write(&path, b"caf\xe9").unwrap();
    let mut rules = PermissionRules::default();
    let settings = json!({"permissions":{"deny":["Read(./blocked.txt)"]}});
    rules
        .add_settings(&cwd, &cwd, false, settings.as_object().unwrap())
        .unwrap();
    let tool = FileChange::write(PermissionMode::Full, |_| false, ProtectedPaths::default())
        .with_permission_rules(Arc::new(rules));
    let result = tool
        .run(
            json!({"path":path,"content":"replacement"}),
            &ToolContext { cwd },
        )
        .await;
    assert_eq!(
        result,
        ToolOutput::rejected("denied by Claude Code settings")
    );
    assert_eq!(std::fs::read(path).unwrap(), b"caf\xe9");
}
