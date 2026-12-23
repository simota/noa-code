use super::*;

#[tokio::test]
async fn auto_mode_sdk_flags_apply_replace_and_clear_the_invocation_policy() {
    let auto = json!({"classifyAllShell":true,"allow":["SDK exception"]});
    let cleared = json!({"subtype":"apply_flag_settings","settings":{"autoMode":null}});
    let patch = |settings| json!({"subtype":"apply_flag_settings","settings":settings});
    let first = patch(json!({"autoMode":auto}));
    let invalid = patch(json!({"autoMode":{"hard_deny":"not a list"},"model":"haiku"}));
    let next = patch(json!({"autoMode":{"soft_deny":["SDK restriction"]}}));
    let mut stream = Stream::spawn(io::empty(), false, false).unwrap();
    let apply = async |stream: &mut Stream, request| -> Value {
        let mut output = Vec::new();
        stream
            .respond(
                &mut output,
                "patch".into(),
                request,
                &mut no_session_control,
                false,
            )
            .await
            .unwrap();
        serde_json::from_slice(&output).unwrap()
    };

    assert_eq!(
        apply(&mut stream, first).await["response"]["subtype"],
        "success"
    );
    assert_eq!(stream.auto_mode_flag(), Some(&auto));

    let response = apply(&mut stream, invalid).await;
    assert_eq!(response["response"]["subtype"], "error");
    assert!(
        response["response"]["error"]
            .as_str()
            .unwrap()
            .contains("autoMode.hard_deny")
    );
    assert_eq!(stream.auto_mode_flag(), Some(&auto));

    assert_eq!(
        apply(&mut stream, next).await["response"]["subtype"],
        "success"
    );
    assert_eq!(
        stream.auto_mode_flag(),
        Some(&json!({"soft_deny":["SDK restriction"]}))
    );
    assert_eq!(
        apply(&mut stream, cleared).await["response"]["subtype"],
        "success"
    );
    assert_eq!(stream.auto_mode_flag(), Some(&Value::Null));
}

#[tokio::test]
async fn seeded_reads_enable_edits_only_for_the_observed_file_version() {
    use noa_code_core::ToolContext;
    use noa_code_tools::{PermissionMode, ProtectedPaths};
    use std::os::unix::fs::MetadataExt;

    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let files = [
        "fresh.txt",
        "stale.txt",
        "unseeded.txt",
        "changed.txt",
        "denied.txt",
    ];
    for file in files {
        std::fs::write(cwd.join(file), "original\nsecond line\n").unwrap();
    }
    let mtime = |name| {
        let metadata = std::fs::metadata(cwd.join(name)).unwrap();
        metadata.mtime() * 1000 + metadata.mtime_nsec() / 1_000_000
    };
    let seed = |id, path, mtime| {
        json!({"type":"control_request","request_id":id,"request":{
            "subtype":"seed_read_state","path":path,"mtime":mtime
        }})
    };
    let frames = [
        seed("fresh", "fresh.txt", mtime("fresh.txt")),
        seed("stale", "stale.txt", mtime("stale.txt") - 1),
        seed("bad", "unseeded.txt", -1),
        seed("change", "changed.txt", mtime("changed.txt")),
        seed("missing", "missing.txt", mtime("fresh.txt")),
        seed("denied", "denied.txt", mtime("denied.txt")),
    ]
    .map(|frame| format!("{frame}\n"))
    .concat();
    let mut stream = Stream::spawn(io::Cursor::new(frames), false, false).unwrap();
    let mut rules = PermissionRules::default();
    let policy = json!({"permissions":{"deny":["Read(./denied.txt)"]}});
    rules
        .add_settings(cwd, cwd, false, policy.as_object().unwrap())
        .unwrap();
    let rules = Arc::new(rules);
    let state = stream.file_read_state().clone();
    stream.configure_repository_registration(
        cwd,
        Vec::new(),
        &ContextFiles::with_skill_sources(cwd, &[], None, None),
        &DirectorySettings::default(),
        rules.clone(),
    );
    let mut output = Vec::new();
    assert!(
        stream
            .next_turn(&mut output, no_session_control)
            .await
            .unwrap()
            .is_none()
    );
    let responses: Vec<Value> = std::str::from_utf8(&output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(responses.len(), 6);
    assert!(
        responses
            .iter()
            .all(|frame| frame["response"]["subtype"] == "success")
    );

    let tools = noa_code_tools::default_tools_with_permissions(
        PermissionMode::Full,
        |_| true,
        ProtectedPaths::default(),
        rules,
    );
    let edit = tools
        .iter()
        .find(|tool| tool.spec().name == "edit")
        .unwrap();
    let read = tools
        .iter()
        .find(|tool| tool.spec().name == "read")
        .unwrap();
    let write = tools
        .iter()
        .find(|tool| tool.spec().name == "write")
        .unwrap();
    let cx = ToolContext { cwd: cwd.into() };
    let change = |path, old, new| edit.run(json!({"path":path,"old":old,"new":new}), &cx);
    noa_code_tools::with_read_state(Some(state.clone()), async {
        let fresh = change("fresh.txt", "original", "edited").await;
        assert!(!fresh.is_error, "{}", fresh.content);
        assert!(!change("fresh.txt", "edited", "edited again").await.is_error);
        assert_eq!(
            std::fs::read_to_string(cwd.join("fresh.txt")).unwrap(),
            "edited again\nsecond line\n"
        );

        std::fs::write(cwd.join("changed.txt"), "original\nnew second line\n").unwrap();
        for (path, reason) in [
            ("stale.txt", "File has not been read yet"),
            ("unseeded.txt", "File has not been read yet"),
            ("changed.txt", "File changed since it was read"),
        ] {
            let rejected = change(path, "original", "unwanted").await;
            assert!(
                rejected.is_error && rejected.content.contains(reason),
                "{path}: {}",
                rejected.content
            );
        }
        assert!(!read.run(json!({"path":"stale.txt"}), &cx).await.is_error);
        assert!(
            !change("stale.txt", "original", "normally edited")
                .await
                .is_error
        );

        assert!(
            !read
                .run(json!({"path":"unseeded.txt","limit":1}), &cx)
                .await
                .is_error
        );
        state.set_implicit_reads(true);
        state.set_read_tool_available(true);
        assert!(change("unseeded.txt", "original", "partial").await.is_error);
        assert!(
            write
                .run(
                    json!({"path":"changed.txt","content":"unwanted overwrite"}),
                    &cx
                )
                .await
                .is_error
        );
        assert!(
            !change("changed.txt", "original", "new model edit")
                .await
                .is_error
        );
        assert!(change("denied.txt", "original", "denied").await.is_error);
        assert_eq!(
            std::fs::read_to_string(cwd.join("denied.txt")).unwrap(),
            "original\nsecond line\n"
        );
        state.set_implicit_reads(false);
        state.clear();
        assert!(
            change("fresh.txt", "edited again", "post-clear")
                .await
                .is_error
        );
    })
    .await;
}

#[tokio::test]
async fn rewind_files_previews_and_restores_a_checkpoint_by_user_message_uuid() {
    use noa_code_core::ToolContext;
    use noa_code_tools::{PermissionMode, ProtectedPaths, checkpoints::with_checkpoint};

    let temporary = noa_code_noa::WorkerFiles::prepare("").unwrap();
    let directory = temporary.task().parent().unwrap().canonicalize().unwrap();
    let workspace = directory.join("project");
    std::fs::create_dir(&workspace).unwrap();
    let store = FileCheckpoints::new(
        directory.join("checkpoints"),
        workspace.clone(),
        Arc::default(),
        PermissionMode::WorkspaceWrite,
        ProtectedPaths::default(),
    );
    let file = workspace.join("notes.txt");
    std::fs::write(&file, "keep\noriginal\n").unwrap();
    let backup = "1590953a-d497-4d61-a85a-70cd37057743";
    let uuid = "c6742796-511f-4718-9f89-02ce2507ed38";
    let checkpoint = store.begin(backup, None).unwrap();
    let writer = noa_code_tools::default_tools(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
    )
    .into_iter()
    .find(|tool| tool.spec().name == "write")
    .unwrap();
    let outcome = with_checkpoint(
        Some(checkpoint),
        writer.run(
            json!({"path":"notes.txt","content":"keep\nchanged\nadded\n"}),
            &ToolContext { cwd: workspace },
        ),
    )
    .await;
    assert!(!outcome.is_error, "{}", outcome.content);
    let request = |id: &str, dry_run: bool| {
        json!({
            "type":"control_request","request_id":id,"request":{
                "subtype":"rewind_files","user_message_id":uuid,"dry_run":dry_run
            }
        })
    };
    let history = FileRewind::new(vec![FileCheckpointRef {
        backup: backup.into(),
        message_uuid: Some(uuid.into()),
    }]);
    let process = |frame: Value| {
        let mut stream =
            Stream::spawn(io::Cursor::new(format!("{frame}\n")), false, false).unwrap();
        stream.configure_file_rewind(history.clone(), store.clone());
        stream
    };
    let mut data = Vec::new();
    assert!(
        process(request("preview", true))
            .next_turn(&mut data, no_session_control)
            .await
            .unwrap()
            .is_none()
    );
    let preview: Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(
        preview["response"]["response"],
        json!({
            "canRewind":true, "filesChanged":[file], "insertions":1, "deletions":2
        })
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "keep\nchanged\nadded\n"
    );
    data.clear();
    let mut invalid = request("invalid", true);
    invalid["request"]["dry_run"] = json!("true");
    assert!(
        process(invalid)
            .next_turn(&mut data, no_session_control)
            .await
            .unwrap()
            .is_none()
    );
    let rejected: Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(rejected["response"]["error"], "dry_run must be a boolean.");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "keep\nchanged\nadded\n"
    );
    data.clear();
    assert!(
        process(request("restore", false))
            .next_turn(&mut data, no_session_control)
            .await
            .unwrap()
            .is_none()
    );
    let restored: Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(
        restored["response"]["response"],
        json!({"canRewind":true,"skippedLinks":0})
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep\noriginal\n");
}

#[tokio::test]
async fn rewind_files_reports_disabled_preview_as_a_result_and_restore_as_an_error() {
    let frames = br#"{"type":"control_request","request_id":"dry","request":{"subtype":"rewind_files","dry_run":true}}
{"type":"control_request","request_id":"wet","request":{"subtype":"rewind_files"}}"#;
    let mut stream = Stream::spawn(&frames[..], false, false).unwrap();
    let mut data = Vec::new();
    assert!(
        stream
            .next_turn(&mut data, no_session_control)
            .await
            .unwrap()
            .is_none()
    );
    let results: Vec<Value> = serde_json::Deserializer::from_slice(&data)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        results[0]["response"],
        json!({
            "subtype":"success","request_id":"dry",
            "response":{"canRewind":false,"error":"File rewinding is not enabled."}
        })
    );
    assert_eq!(
        results[1]["response"],
        json!({
            "subtype":"error","request_id":"wet","error":"File rewinding is not enabled."
        })
    );
}

#[test]
fn sdk_registration_refuses_the_children_of_a_retargeted_launch_alias() {
    let temporary =
        std::env::temp_dir().join(crate::managed_sessions::random_session_id().unwrap());
    let cwd = temporary.join("work");
    let approved = temporary.join("approved");
    let other = temporary.join("other");
    for path in [&cwd, &approved, &other] {
        std::fs::create_dir_all(path.join("child")).unwrap();
    }
    let cwd = cwd.canonicalize().unwrap();
    let approved = approved.canonicalize().unwrap();
    let alias = temporary.join("alias");
    std::os::unix::fs::symlink(&approved, &alias).unwrap();
    let rules = Arc::new(PermissionRules::default());
    let workspace = WorkspaceRegistration {
        context: ContextFiles::with_workspace_directories(
            &cwd,
            &[],
            Some("skills"),
            None,
            rules.clone(),
            &[],
        ),
        directories: DirectorySettings::default(),
        launch_roots: Arc::from([(alias.clone(), approved.clone())]),
        cwd,
        rules,
    };
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&other, &alias).unwrap();
    let result = workspace.register(&serde_json::json!({"directory": approved.join("child")}));
    assert!(result.unwrap_err().contains("launch-time --add-dir root"));
    assert!(
        workspace
            .context
            .explicit_workspace_directories()
            .is_empty()
    );
    std::fs::remove_dir_all(temporary).unwrap();
}
