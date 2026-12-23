use super::*;

#[tokio::test]
async fn bash_approval_can_run_the_current_command_and_review_the_next_in_auto_mode() {
    for (mode, command, expected, error) in [
        (
            ClaudePermissionMode::Manual,
            "printf approved",
            "exit: 0\napproved",
            false,
        ),
        (
            ClaudePermissionMode::AcceptEdits,
            "exit 1",
            "exit: 1\n",
            true,
        ),
    ] {
        let workspace = noa_code_tools::tempdir().unwrap();
        let mut hooks =
            auto_test_session(workspace.path(), [(CLASSIFIER_DENY, StopReason::EndTurn)]);
        hooks.session.print = false;
        hooks.session.approval_terminal = true;
        hooks
            .session
            .permissions
            .restore_session(Some(mode), None)
            .unwrap();
        let approved = noa_code_tools::with_approval(
            move |request| {
                let ApprovalRequest::BashWithAuto {
                    command: pending,
                    switch_to_auto,
                } = request
                else {
                    panic!("Bash approval must offer Auto mode");
                };
                assert_eq!(pending, command);
                switch_to_auto.store(true, std::sync::atomic::Ordering::Relaxed);
                true
            },
            run_auto_test_shell(&hooks, "approved", command),
        )
        .await;
        assert_eq!(approved.content, expected);
        assert_eq!(approved.is_error, error);
        assert_eq!(
            hooks.session.permissions.active_mode(),
            Some(ClaudePermissionMode::Auto)
        );
        let next = run_auto_test_shell(&hooks, "next", "printf denied").await;
        assert!(next.is_error);
        assert!(
            next.content.contains("Fixture requires review"),
            "{}",
            next.content
        );
    }
}

#[tokio::test]
async fn bash_approval_forced_by_a_rule_or_hook_keeps_the_current_mode() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut hooks = auto_test_session(workspace.path(), []);
    hooks.session.print = false;
    hooks.session.approval_terminal = true;
    hooks
        .session
        .permissions
        .restore_session(Some(ClaudePermissionMode::Manual), None)
        .unwrap();
    hooks
        .session
        .permissions
        .apply_sdk_updates(
            workspace.path(),
            &json!([{
                "type":"addRules", "destination":"session", "behavior":"ask",
                "rules":[{"toolName":"Bash", "ruleContent":"printf ask-rule"}]
            }]),
        )
        .unwrap();
    std::fs::write(
        workspace.path().join("hook.json"),
        json!({"hookSpecificOutput":{
            "hookEventName":"PreToolUse", "permissionDecision":"ask",
            "permissionDecisionReason":"Fixture hook requires approval"
        }})
        .to_string(),
    )
    .unwrap();
    hooks.directories.configure_hooks(json!({"hooks":{"PreToolUse":[{
            "matcher":"Bash","hooks":[{"type":"command","if":"Bash(printf ask-hook)","command":"cat hook.json"}]
        }]}}).as_object().unwrap(), true, workspace.path());
    for (id, command, expected) in [
        ("rule", "printf ask-rule", "exit: 0\nask-rule"),
        ("hook", "printf ask-hook", "exit: 0\nask-hook"),
    ] {
        let output = noa_code_tools::with_approval(
            |request| {
                assert!(matches!(request, ApprovalRequest::Tool { .. }));
                true
            },
            run_auto_test_shell(&hooks, id, command),
        )
        .await;
        assert_eq!(output.content, expected);
        assert_eq!(
            hooks.session.permissions.active_mode(),
            Some(ClaudePermissionMode::Manual)
        );
    }
}

#[tokio::test]
async fn bash_approval_uses_the_ordinary_prompt_when_auto_mode_is_disabled() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let mut hooks = configured_tool_hooks(
        cwd,
        json!({"disableAutoMode":"disable",
            "hooks":{"PermissionDenied":[{"matcher":"Bash","hooks":[{"type":"command","command":"true"}]}]}
        }),
    );
    hooks
        .session
        .permissions
        .restore_session(Some(ClaudePermissionMode::Manual), None)
        .unwrap();
    hooks.session.approval_terminal = true;
    hooks.session.auto_classifier = auto_test_session(cwd, []).session.auto_classifier;
    let output = noa_code_tools::with_approval(
        |request| {
            assert!(matches!(
                request,
                ApprovalRequest::Tool { name: "Bash", .. }
            ));
            true
        },
        run_auto_test_shell(&hooks, "ordinary", "printf approved"),
    )
    .await;
    assert_eq!(output.content, "exit: 0\napproved");
    assert_eq!(
        hooks.session.permissions.active_mode(),
        Some(ClaudePermissionMode::Manual)
    );
}

#[tokio::test]
async fn doctor_counts_auto_mode_denials_without_counting_classifier_refusals() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let mut hooks = auto_test_session(
        &cwd,
        [
            (CLASSIFIER_DENY, StopReason::EndTurn),
            ("refused", StopReason::Refusal(None)),
            (CLASSIFIER_DENY, StopReason::EndTurn),
        ],
    );
    let mut settings = crate::settings::Settings::default();
    settings.directories = hooks.directories.clone();
    hooks.session.session_id = settings.directories.ensure_hook_session().unwrap();
    hooks.session.permissions = hooks
        .session
        .permissions
        .clone()
        .with_auto_mode(&settings, None);
    hooks.session.print = false;
    hooks.session.approval_terminal = true;
    let command = "cat readable.txt";
    for id in ["first", "refused"] {
        assert!(run_auto_test_shell(&hooks, id, command).await.is_error);
        assert!(
            hooks
                .session
                .permissions
                .doctor_read_suggestions(&cwd)
                .is_empty()
        );
    }
    assert!(
        run_auto_test_shell(&hooks, "second", command)
            .await
            .is_error
    );
    assert_eq!(
        hooks.session.permissions.doctor_read_suggestions(&cwd),
        [(command.to_owned(), 2)]
    );
}

#[tokio::test]
async fn doctor_preapproves_only_the_repeated_read_command_after_confirmation() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    std::fs::create_dir(cwd.join(".claude")).unwrap();
    let file = cwd.join(".claude/settings.local.json");
    let initial = json!({
        "autoMemoryEnabled":false,
        "permissions":{"deny":["Bash(cat blocked.txt)"]}
    });
    std::fs::write(&file, initial.to_string()).unwrap();
    std::fs::write(cwd.join("readable.txt"), "Read-only fixture output.\n").unwrap();
    let settings = crate::settings::Settings::load_with_managed(
        &cwd,
        None,
        noa_code_agent::InstructionSources::ALL,
        None,
        &cwd.join("managed"),
    )
    .unwrap();
    let mode = PermissionMode::WorkspaceWrite;
    let mut hooks = configured_tool_hooks(
        &cwd,
        json!({
            "hooks":{"PreToolUse":[{"matcher":"Read","hooks":[{"type":"command","command":"true"}]}]}
        }),
    );
    hooks.session.rules = settings.permissions.clone();
    hooks.session.permissions = permission_controls::Controls::new(
        settings.permissions.clone(),
        mode,
        "default",
        false,
        (false, false),
        Arc::default(),
        Vec::new(),
    )
    .with_permission_files(
        settings
            .permission_files
            .clone()
            .with_test_state(cwd.join("private-state")),
        Vec::new(),
    )
    .with_auto_mode(&settings, None);
    hooks
        .session
        .permissions
        .restore_session(Some(ClaudePermissionMode::Manual), None)
        .unwrap();
    hooks.session.session_id = settings.directories.ensure_hook_session().unwrap();
    hooks.session.approval_terminal = true;
    let permissions = &hooks.session.permissions;
    let command = "cat readable.txt";
    for (id, command) in [
        ("first", command),
        ("first", command),
        ("write", "touch changed"),
    ] {
        assert!(run_auto_test_shell(&hooks, id, command).await.is_error);
    }
    assert!(permissions.doctor_read_suggestions(&cwd).is_empty());
    assert!(
        run_auto_test_shell(&hooks, "second", command)
            .await
            .is_error
    );
    assert_eq!(
        permissions.doctor_read_suggestions(&cwd),
        [(command.to_owned(), 2)]
    );
    let protected = ProtectedPaths::default();
    let check = |path: &Path| {
        permissions
            .rules()
            .permits_confirmed_file_update(&cwd, path, mode, &protected)
    };
    let stored = || serde_json::from_slice::<Value>(&std::fs::read(&file).unwrap()).unwrap();
    crate::doctor::offer_read_permissions(
        &cwd,
        permissions,
        |_| false,
        |_| panic!("protected settings must be skipped"),
    );
    for answer in [false, true] {
        let mut offered = 0;
        crate::doctor::offer_read_permissions(&cwd, permissions, check, |request| {
            let ApprovalRequest::Tool { name, target } = request else {
                panic!("expected a doctor approval");
            };
            assert_eq!(name, "read-only permission");
            assert!(target.contains("Add Bash(cat readable.txt)"), "{target}");
            assert!(target.contains("after 2 denied calls"), "{target}");
            offered += 1;
            answer
        });
        assert_eq!(offered, 1);
        if !answer {
            assert_eq!(stored(), initial);
        }
    }
    assert_eq!(
        stored()["permissions"]["allow"],
        json!(["Bash(cat readable.txt)"])
    );
    assert_eq!(
        stored()["permissions"]["deny"],
        initial["permissions"]["deny"]
    );
    assert_eq!(stored()["autoMemoryEnabled"], initial["autoMemoryEnabled"]);
    assert!(permissions.doctor_read_suggestions(&cwd).is_empty());
    let read = run_auto_test_shell(&hooks, "allowed", command).await;
    assert!(!read.is_error, "{}", read.content);
    assert!(read.content.contains("Read-only fixture output."));
    assert!(
        run_auto_test_shell(&hooks, "different", "cat ./readable.txt")
            .await
            .is_error
    );
    assert!(
        run_auto_test_shell(&hooks, "blocked", "cat blocked.txt")
            .await
            .is_error
    );
    assert!(!cwd.join("changed").exists());
}

#[tokio::test]
async fn auto_mode_skips_review_for_a_matching_narrow_bash_allow_rule() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let hooks = auto_test_session(
        cwd,
        std::iter::repeat_n((CLASSIFIER_DENY, StopReason::EndTurn), 2),
    );
    hooks
        .session
        .permissions
        .apply_sdk_updates(
            cwd,
            &json!([{
                "type":"addRules", "destination":"session", "behavior":"allow",
                "rules":[{"toolName":"Bash", "ruleContent":"printf fixture-*"}]
            }]),
        )
        .unwrap();
    let allowed = run_auto_test_shell(&hooks, "allowed", "printf fixture-ok").await;
    assert_eq!(allowed.content, "exit: 0\nfixture-ok");
    let mixed = run_auto_test_shell(&hooks, "mixed", "printf fixture-ok && printf other").await;
    assert!(mixed.is_error);
    assert!(mixed.content.contains("Fixture requires review"));
    hooks.session.rules.set_classify_all_shell(true);
    let forced = run_auto_test_shell(&hooks, "forced", "printf fixture-ok").await;
    assert!(forced.is_error);
    assert!(forced.content.contains("Fixture requires review"));
}
