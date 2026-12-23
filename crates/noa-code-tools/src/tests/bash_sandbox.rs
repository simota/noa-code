use super::*;

#[cfg(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
#[tokio::test]
async fn bash_sandbox_allows_added_workspace_writes_only_under_approved_roots() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    for name in ["workspace", "added", "outside"] {
        std::fs::create_dir(root.join(name)).unwrap();
    }
    let cwd = root.join("workspace");
    let rules = Arc::new(PermissionRules::default());
    let bash = Bash::new(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
    )
    .with_permission_rules(rules.clone());
    let before = bash
        .run(
            json!({"command":"printf denied > ../added/note"}),
            &cx(&cwd),
        )
        .await;
    assert!(before.is_error);
    assert!(!root.join("added/note").exists());
    rules.add_directory(&cwd, Path::new("../added")).unwrap();
    let out = bash
        .run(json!({"command":"printf ok > ../added/note"}), &cx(&cwd))
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(
        std::fs::read_to_string(root.join("added/note")).unwrap(),
        "ok"
    );
    let out = bash
        .run(
            json!({"command":"printf denied > ../outside/note"}),
            &cx(&cwd),
        )
        .await;
    assert!(out.is_error);
    assert!(!root.join("outside/note").exists());
    std::fs::rename(root.join("added"), root.join("renamed")).unwrap();
    std::os::unix::fs::symlink(root.join("outside"), root.join("added")).unwrap();
    let out = bash
        .run(
            json!({"command":"printf denied > ../added/note"}),
            &cx(&cwd),
        )
        .await;
    assert!(out.is_error);
    assert!(!root.join("outside/note").exists());
}

#[cfg(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
#[tokio::test]
async fn sandbox_modes_and_approved_retry() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let context = cx(workspace.path());
    let outside_file = outside.path().join("result");
    let command = format!("printf test > '{}'", outside_file.display());
    let workspace_bash = Bash::new(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
    );
    assert!(
        !workspace_bash
            .run(json!({"command": "printf ok > local"}), &context)
            .await
            .is_error
    );
    let denied = workspace_bash
        .run(json!({"command": command}), &context)
        .await;
    assert!(denied.is_error, "{denied:?}");
    assert!(!outside_file.exists());
    let read_only = Bash::new(
        PermissionMode::ReadOnly,
        |_| panic!("read-only cannot escalate"),
        ProtectedPaths::default(),
    );
    assert!(
        read_only
            .run(json!({"command": "printf denied > local"}), &context)
            .await
            .is_error
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("local")).unwrap(),
        "ok"
    );
    let approved = Bash::new(
        PermissionMode::WorkspaceWrite,
        |request| matches!(request, ApprovalRequest::Command(command) if command.starts_with("printf test > ")),
        ProtectedPaths::default(),
    );
    assert!(
        !approved
            .run(json!({"command": command}), &context)
            .await
            .is_error
    );
    assert_eq!(std::fs::read_to_string(outside_file).unwrap(), "test");
}

#[cfg(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
#[tokio::test]
async fn configured_sandbox_auto_allow_still_enforces_isolation_and_permission_rules() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let context = cx(workspace.path());
    let outside_file = outside.path().join("result");
    let rules = Arc::new(PermissionRules::default());
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    let sandbox = json!({"sandbox":{
            "enabled": true, "autoAllowBashIfSandboxed": true, "allowUnsandboxedCommands": false
        }, "permissions":{"ask":["Bash(printf needs-confirmation)"],"deny":["Bash(printf forbidden)"]}});
    rules.replace_file_permissions(
        context.cwd.join("settings.json"),
        FilePermissions::compile(
            &context.cwd,
            &context.cwd,
            false,
            sandbox.as_object().unwrap(),
            &serde_json::Map::new(),
        )
        .unwrap(),
    );
    let bash = Bash::new(
        PermissionMode::Full,
        |request| match request {
            ApprovalRequest::Tool {
                target: "printf needs-confirmation",
                ..
            } => false,
            _ => panic!("unexpected Bash approval"),
        },
        ProtectedPaths::default(),
    )
    .with_permission_rules(rules.clone());
    assert!(bash.available());
    assert!(!rules.can_use_shell());
    assert!(
        !bash
            .run(json!({"command":"printf ok > local"}), &context)
            .await
            .is_error
    );
    assert!(
        bash.run(json!({"command":"printf needs-confirmation"}), &context)
            .await
            .is_error
    );
    assert!(
        bash.run(json!({"command":"printf forbidden"}), &context)
            .await
            .is_error
    );

    let outside_command =
        json!({"command":format!("printf denied > '{}'", outside_file.display())});
    assert!(bash.run(outside_command.clone(), &context).await.is_error);
    assert!(!outside_file.exists());
    let pending = bash
        .prepare(outside_command, false, &context)
        .await
        .unwrap();
    rules.update_file_sandbox(
        context.cwd.join("settings.json"),
        &[
            (SandboxControl::Enabled, None),
            (SandboxControl::AutoAllow, None),
            (SandboxControl::AllowUnsandboxed, None),
        ],
    );
    rules
        .set_mode(Some(ClaudePermissionMode::BypassPermissions))
        .unwrap();
    assert!(pending.run(&context).await.is_error);
    assert!(!outside_file.exists());
}

#[cfg(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
#[tokio::test]
async fn configured_sandbox_write_paths_allow_only_the_authorized_file_and_directory() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let approved_dir = outside.path().join("output");
    let approved_file = outside.path().join("log");
    let unapproved = outside.path().join("private.txt");
    std::fs::create_dir(&approved_dir).unwrap();
    std::fs::write(&approved_file, "old").unwrap();
    let cx = cx(workspace.path());
    let rules = Arc::new(PermissionRules::default());
    let fields = json!({"sandbox":{
        "enabled":true, "allowUnsandboxedCommands":false,
        "filesystem":{"allowWrite":["output", "log", "missing"]}
    }});
    let layer = FilePermissions::compile(
        &cx.cwd,
        outside.path(),
        false,
        fields.as_object().unwrap(),
        &serde_json::Map::new(),
    )
    .unwrap();
    rules.replace_file_permissions(outside.path().join("settings.json"), layer);
    let bash = Bash::new(
        PermissionMode::Full,
        |_| panic!("unexpected Bash approval"),
        ProtectedPaths::default(),
    )
    .with_permission_rules(rules.clone());
    assert!(bash.available());
    let write = |path: &Path| json!({"command":format!("printf test > '{}'", path.display())});
    assert!(!bash.run(write(&approved_file), &cx).await.is_error);
    assert!(
        !bash
            .run(write(&approved_dir.join("created")), &cx)
            .await
            .is_error
    );
    assert!(bash.run(write(&unapproved), &cx).await.is_error);
    assert_eq!(std::fs::read_to_string(&approved_file).unwrap(), "test");
    assert_eq!(
        std::fs::read_to_string(approved_dir.join("created")).unwrap(),
        "test"
    );
    assert!(!unapproved.exists());
    assert!(!rules.additional_directories().contains(&approved_dir));

    std::fs::rename(&approved_dir, outside.path().join("old-output")).unwrap();
    std::fs::create_dir(&approved_dir).unwrap();
    assert!(
        bash.run(write(&approved_dir.join("created")), &cx)
            .await
            .is_error
    );
    assert!(!approved_dir.join("created").exists());
}

#[cfg(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
#[tokio::test]
async fn sandbox_write_deny_takes_precedence_and_survives_command_preparation() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("work");
    let denied = root.path().join("denied");
    let allowed = root.path().join("allowed");
    for path in [&cwd, &denied, &allowed] {
        std::fs::create_dir(path).unwrap();
    }
    let context = cx(&cwd);
    let rules = Arc::new(PermissionRules::default());
    let source = context.cwd.join("settings.json");
    let apply = |denials: &[&Path]| {
        let settings = json!({"sandbox":{"enabled":true,"filesystem":{
            "allowWrite":[denied, allowed], "denyWrite":denials,
        }}});
        let layer = FilePermissions::compile(
            &context.cwd,
            &context.cwd,
            false,
            settings.as_object().unwrap(),
            &serde_json::Map::new(),
        )
        .unwrap();
        rules.replace_file_permissions(source.clone(), layer);
    };
    apply(&[&denied]);
    let bash = Bash::new(
        PermissionMode::Full,
        |_| panic!("unexpected Bash approval"),
        ProtectedPaths::default(),
    )
    .with_permission_rules(rules.clone());
    assert!(bash.available());
    let write = |path: &Path| json!({"command":format!("printf test > '{}'", path.display())});
    assert!(
        !bash
            .run(write(&allowed.join("ok")), &context)
            .await
            .is_error
    );
    assert!(
        bash.run(write(&denied.join("blocked")), &context)
            .await
            .is_error
    );
    assert!(!denied.join("blocked").exists());
    let queued = bash
        .prepare(write(&denied.join("queued")), false, &context)
        .await
        .unwrap();
    apply(&[]);
    assert!(queued.run(&context).await.is_error);
    assert!(!denied.join("queued").exists());
    assert!(
        !bash
            .run(write(&denied.join("new-policy")), &context)
            .await
            .is_error
    );
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
#[tokio::test]
async fn sandbox_denial_inside_a_writable_landlock_root_refuses_to_start_bash() {
    let root = tempfile::tempdir().unwrap();
    let context = cx(root.path());
    let rules = Arc::new(PermissionRules::default());
    let settings =
        json!({"sandbox":{"enabled":true,"filesystem":{"denyWrite":["future-private"]}}});
    let layer = FilePermissions::compile(
        &context.cwd,
        &context.cwd,
        false,
        settings.as_object().unwrap(),
        &serde_json::Map::new(),
    )
    .unwrap();
    rules.replace_file_permissions(context.cwd.join("settings.json"), layer);
    let bash = Bash::new(
        PermissionMode::WorkspaceWrite,
        |_| panic!("sandbox setup cannot request an unsandboxed retry"),
        ProtectedPaths::default(),
    )
    .with_permission_rules(rules);
    let output = bash
        .run(json!({"command":"printf opened > marker"}), &context)
        .await;
    assert!(
        output.is_error && output.content.contains("cannot exclude a denied path"),
        "{output:?}"
    );
    assert!(!context.cwd.join("marker").exists());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn sandbox_denies_specific_files_on_seatbelt() {
    let root = tempfile::tempdir().unwrap();
    let context = cx(root.path());
    std::fs::write(context.cwd.join("private"), "fixture").unwrap();
    std::fs::write(context.cwd.join("immutable"), "old").unwrap();
    let rules = Arc::new(PermissionRules::default());
    let settings = json!({"sandbox":{"enabled":true,"filesystem":{"denyRead":["private"],"denyWrite":["immutable"]}}});
    let layer = FilePermissions::compile(
        &context.cwd,
        &context.cwd,
        false,
        settings.as_object().unwrap(),
        &serde_json::Map::new(),
    )
    .unwrap();
    rules.replace_file_permissions(context.cwd.join("settings.json"), layer);
    let bash = Bash::new(
        PermissionMode::WorkspaceWrite,
        |_| panic!("unexpected Bash approval"),
        ProtectedPaths::default(),
    )
    .with_permission_rules(rules);
    assert!(
        !bash
            .run(
                json!({"command":"printf value > ordinary; cat ordinary"}),
                &context
            )
            .await
            .is_error
    );
    assert!(
        bash.run(json!({"command":"cat private"}), &context)
            .await
            .is_error
    );
    assert!(
        bash.run(json!({"command":"printf changed > immutable"}), &context)
            .await
            .is_error
    );
    assert_eq!(
        std::fs::read_to_string(context.cwd.join("immutable")).unwrap(),
        "old"
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn seatbelt_enforces_read_and_edit_deny_rules_and_glob_sandbox_denials() {
    let root = tempfile::tempdir().unwrap();
    let context = cx(root.path());
    for directory in ["nested/deeper", "locked", "hidden"] {
        std::fs::create_dir_all(context.cwd.join(directory)).unwrap();
    }
    for file in [
        "nested/deeper/app-secret.txt",
        "nested/plain.txt",
        "locked/file",
        "hidden/key",
        ".env",
    ] {
        std::fs::write(context.cwd.join(file), "fixture").unwrap();
    }
    let rules = Arc::new(PermissionRules::default());
    let settings = json!({
        "permissions":{"deny":["Read(./**/*secret*.txt)","Read(./.env)","Edit(./locked/**)"]},
        "sandbox":{"enabled":true,"filesystem":{"denyRead":["./hidden/*"]}}
    });
    let layer = FilePermissions::compile(
        &context.cwd,
        &context.cwd,
        false,
        settings.as_object().unwrap(),
        &serde_json::Map::new(),
    )
    .unwrap();
    rules.replace_file_permissions(context.cwd.join("settings.json"), layer);
    assert!(rules.can_use_bash());
    let bash = Bash::new(
        PermissionMode::WorkspaceWrite,
        |_| panic!("unexpected Bash approval"),
        ProtectedPaths::default(),
    )
    .with_permission_rules(rules);
    let ordinary = bash
        .run(
            json!({"command":"cat nested/plain.txt; printf value > nested/new; cat nested/new"}),
            &context,
        )
        .await;
    assert!(!ordinary.is_error, "{ordinary:?}");
    for command in [
        "cat nested/deeper/app-secret.txt",
        "cat .env",
        "cat hidden/key",
        "printf changed > locked/file",
    ] {
        let output = bash.run(json!({"command":command}), &context).await;
        assert!(output.is_error, "{command}: {output:?}");
    }
    assert_eq!(
        std::fs::read_to_string(context.cwd.join("locked/file")).unwrap(),
        "fixture"
    );
}

#[cfg(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
#[tokio::test]
async fn worktree_isolation_disallows_external_bash_writes_even_with_added_roots_and_bypass() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let cwd = root.join("worktree");
    std::fs::create_dir(&cwd).unwrap();
    let mut rules = PermissionRules::default();
    rules.restrict_worktree(cwd.clone());
    rules.add_directory(&cwd, &root).unwrap();
    rules
        .set_mode(Some(ClaudePermissionMode::BypassPermissions))
        .unwrap();
    let bash = Bash::new(
        PermissionMode::Full,
        |_| panic!("isolated Bash must not request an unsandboxed retry"),
        ProtectedPaths::default(),
    )
    .with_permission_rules(Arc::new(rules));
    let context = cx(&cwd);
    let inside = bash
        .run(json!({"command":"printf ok > local"}), &context)
        .await;
    assert!(!inside.is_error, "{inside:?}");
    let outside = bash
        .run(json!({"command":"printf denied > ../original"}), &context)
        .await;
    assert!(outside.is_error);
    assert!(!root.join("original").exists());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn seatbelt_blocks_protected_files_but_can_write_elsewhere_in_the_workspace() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let policy = ProtectedPaths::new(&cwd, &["Cargo.lock".into(), "vendor/**".into()]);
    std::fs::create_dir(cwd.join("vendor")).unwrap();
    for mode in [PermissionMode::WorkspaceWrite, PermissionMode::Full] {
        let bash = Bash::new(mode, |_| false, policy.clone());
        let cx = cx(&cwd);
        let out = bash.run(json!({"command":"printf ok > source"}), &cx).await;
        assert!(!out.is_error, "{out:?}");
        assert!(
            bash.run(json!({"command":"printf denied > Cargo.lock"}), &cx)
                .await
                .is_error
        );
        assert!(
            bash.run(json!({"command":"printf denied > vendor/locked"}), &cx)
                .await
                .is_error
        );
        assert!(!cwd.join("Cargo.lock").exists());
        assert!(!cwd.join("vendor/locked").exists());
    }
}

#[cfg(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
#[tokio::test]
async fn shell_permission_replacement_runs_only_the_approved_command() {
    let workspace = tempfile::tempdir().unwrap();
    let context = cx(workspace.path());
    let rules = PermissionRules::default();
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    let bash = Bash::new(
        PermissionMode::WorkspaceWrite,
        |_| panic!("approval belongs to the active permission prompt"),
        ProtectedPaths::default(),
    )
    .with_permission_rules(Arc::new(rules));
    let command = "printf original > original.txt";
    let result = with_permission_prompt(
            move |request, input, _| {
                    assert!(matches!(request, ApprovalRequest::Tool { name: "Bash", target } if target == command));
                    assert_eq!(input["command"], command);
                    Box::pin(async {
                    Ok(Some(PermissionReplacement {
                        input: json!({"command":"printf approved >> approved.txt"}),
                        from_hook: false,
                    }))
                    })
                },
                bash.run(json!({"command":command}), &context),
            )
            .await;
    assert!(!result.is_error, "{result:?}");
    assert!(!workspace.path().join("original.txt").exists());
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("approved.txt")).unwrap(),
        "approved"
    );
}
