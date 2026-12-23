use super::*;

#[test]
fn mcp_deny_and_ask_take_precedence_over_literal_server_grants() {
    let mut rules = PermissionRules::default();
    let root = Path::new("/");
    rules
        .add_settings(
            root,
            root,
            false,
            serde_json::json!({"permissions": {
                "allow":["mcp__example__*", "mcp__*"],
                "deny":["mcp__example__delete*"],
                "ask":["mcp__example__update*"]
            }})
            .as_object()
            .unwrap(),
        )
        .unwrap();
    for (tool, mode, expected) in [
        (
            "mcp__example__read",
            PermissionMode::WorkspaceWrite,
            Access::Allow,
        ),
        (
            "mcp__elsewhere__read",
            PermissionMode::WorkspaceWrite,
            Access::Ask,
        ),
        ("mcp__example__delete", PermissionMode::Full, Access::Deny),
        ("mcp__example__update", PermissionMode::Full, Access::Ask),
        ("mcp__example__read", PermissionMode::ReadOnly, Access::Deny),
    ] {
        assert!(rules.mcp_access(tool, mode) == expected, "{tool}");
    }
}

#[test]
fn plan_mode_allows_the_permission_responder_under_existing_mcp_rules() {
    let mut rules = PermissionRules::default();
    let root = Path::new("/");
    rules
        .add_settings(
            root,
            root,
            false,
            json!({"permissions":{
                "allow":["mcp__example__approve"],
                "ask":["mcp__example__ask"],
                "deny":["mcp__example__deny"]
            }})
            .as_object()
            .unwrap(),
        )
        .unwrap();
    rules.set_mode(Some(ClaudePermissionMode::Plan)).unwrap();
    let mode = PermissionMode::WorkspaceWrite;
    assert!(rules.mcp_access("mcp__example__approve", mode) == Access::Deny);
    for (tool, expected) in [
        ("mcp__example__approve", Access::Allow),
        ("mcp__example__ask", Access::Ask),
        ("mcp__example__deny", Access::Deny),
    ] {
        assert!(rules.mcp_permission_prompt_access(tool, mode) == expected);
    }
    assert!(
        rules.mcp_permission_prompt_access("mcp__example__approve", PermissionMode::ReadOnly)
            == Access::Deny
    );
}

#[test]
fn mcp_skill_approval_checks_the_version_scope_and_active_mode() {
    let cwd = Path::new("/workspace");
    let path = cwd.join("personal/settings.json");
    let mut rules = PermissionRules::default();
    let user = json!({"permissions":{"allow":["Skill(docs:guide@sha256:approved)","Skill(mcp__docs__*)"]}});
    rules.replace_file_permissions(
        path.clone(),
        FilePermissions::compile(cwd, cwd, false, user.as_object().unwrap(), &Map::new()).unwrap(),
    );
    let names = ["docs:guide", "mcp__docs__guide", "mcp__docs__*"];
    let check = |rules: &PermissionRules, revision, allow_all_versions, bypass_available| {
        rules.mcp_skill_access(
            &names,
            "report.txt",
            crate::mcp::SkillApprovalPolicy {
                user_settings: Some(&path),
                version_rule: revision,
                allow_all_versions,
                mode: PermissionMode::WorkspaceWrite,
                bypass_available,
                nested: false,
            },
        )
    };
    let approved = "docs:guide@sha256:approved";
    let changed = "docs:guide@sha256:changed";
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    assert!(check(&rules, approved, false, false).0 == Access::Allow);
    assert!(check(&rules, changed, false, false).0 == Access::Ask);
    assert!(check(&rules, changed, true, false).0 == Access::Allow);
    rules.set_mode(Some(ClaudePermissionMode::Auto)).unwrap();
    assert!(check(&rules, changed, false, false).0 == Access::Review);
    rules.set_mode(Some(ClaudePermissionMode::Plan)).unwrap();
    assert!(check(&rules, approved, true, false) == (Access::Ask, false));
    assert!(check(&rules, approved, false, true).0 == Access::Allow);
    rules
        .add_settings(
            cwd,
            cwd,
            false,
            json!({"permissions":{"ask":["Skill(mcp__docs__*)"]}})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    rules
        .set_mode(Some(ClaudePermissionMode::BypassPermissions))
        .unwrap();
    assert!(check(&rules, approved, true, true) == (Access::Ask, false));
}

#[test]
fn auto_mode_distinguishes_narrow_shell_allows_and_explicit_permission_rules() {
    let cwd = Path::new("/workspace");
    let mut rules = PermissionRules::default();
    rules.set_mode(Some(ClaudePermissionMode::Auto)).unwrap();
    rules
        .add_allow_rules(
            cwd,
            cwd,
            [
                "Bash(printf approved)",
                "Bash(printf fixture-*)",
                "Bash(git status:*)",
                "Bash(git log * main)",
                "Bash(git *)",
                "Bash(git config *)",
                "Bash(npm run *)",
                "Bash(npm test *)",
                "Bash(/usr/bin/python3.12 *)",
                "Bash(timeout *)",
                "Bash(* --version)",
                "Bash($HOME/bin/*)",
                "Bash(rm *)",
            ],
        )
        .unwrap();
    assert!(rules.shell_command_access("Bash", "$HOME/bin/fixture") == Access::Review);
    rules.add_settings(
            cwd, cwd, false,
            json!({"permissions":{"ask":["Bash(printf fixture-confirm)"],"deny":["Bash(printf fixture-blocked)"]}})
                .as_object().unwrap(),
        ).unwrap();

    for (command, expected) in [
        ("printf approved", Access::Allow),
        ("printf fixture-ok", Access::Allow),
        ("git status", Access::Allow),
        ("git status --short && printf fixture-ok", Access::Allow),
        ("git log --oneline main", Access::Allow),
        ("git status --short && printf unrelated", Access::Review),
        ("git status --short > fixture.txt", Access::Review),
        ("git config --list", Access::Review),
        ("npm test --silent", Access::Allow),
        ("npm run fixture", Access::Review),
        ("/usr/bin/python3.12 fixture.py", Access::Review),
        ("timeout 1 true", Access::Review),
        ("printf --version", Access::Review),
        ("$HOME/bin/fixture", Access::Deny),
        ("rm fixture", Access::Review),
        ("printf review", Access::Review),
        ("printf fixture-confirm", Access::Ask),
        ("printf fixture-blocked", Access::Deny),
    ] {
        assert!(
            rules.shell_command_access("Bash", command) == expected,
            "{command}"
        );
    }
    rules.set_classify_all_shell(true);
    assert!(rules.shell_command_access("Bash", "printf fixture-ok") == Access::Review);
    assert!(rules.shell_command_access("Bash", "printf approved") == Access::Review);
    assert!(rules.shell_command_access("Bash", "printf fixture-confirm") == Access::Ask);
    assert!(rules.shell_command_access("Bash", "printf fixture-blocked") == Access::Deny);
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    assert!(rules.shell_command_access("Bash", "npm run fixture") == Access::Allow);
    assert!(rules.shell_command_access("Bash", "git config --list") == Access::Allow);
}

#[tokio::test]
async fn auto_mode_respects_send_message_rules_and_pre_tool_approval() {
    let cwd = Path::new("/workspace");
    let rules = PermissionRules::default();
    rules.set_mode(Some(ClaudePermissionMode::Auto)).unwrap();
    let input = json!({"to":"reviewer", "message":"Read the first fixture."});
    let approved = || rules.authorize_send_message(|_| false, &input);
    let install = |name: &str, settings: Value| {
        let layer =
            FilePermissions::compile(cwd, cwd, false, settings.as_object().unwrap(), &Map::new())
                .unwrap();
        rules.replace_file_permissions(cwd.join(name), layer);
    };

    assert!(approved().await.is_err());
    assert!(
        crate::hooks::with_tool_approval("SendMessage".into(), approved())
            .await
            .is_ok()
    );
    install("user", json!({"permissions":{"allow":["SendMessage(*)"]}}));
    assert!(approved().await.is_ok());
    install("project", json!({"permissions":{"ask":["SendMessage"]}}));
    assert!(
        crate::hooks::with_tool_approval("SendMessage".into(), approved())
            .await
            .is_err()
    );
    install("managed", json!({"permissions":{"deny":["SendMessage"]}}));
    assert!(
        rules
            .authorize_send_message(|_| true, &input)
            .await
            .is_err()
    );
    install("project", json!({}));
    install("managed", json!({}));
    assert!(approved().await.is_ok());
    install("user", json!({}));
    assert!(approved().await.is_err());
}

#[test]
fn auto_mode_allows_workspace_edits_and_keeps_explicit_file_confirmation() {
    let cwd = Path::new("/workspace");
    let mut rules = PermissionRules::default();
    rules.set_mode(Some(ClaudePermissionMode::Auto)).unwrap();
    rules
        .add_settings(
            cwd,
            cwd,
            false,
            json!({"permissions":{"ask":["Write(./review.txt)"]}})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    for (path, expected) in [
        ("/workspace/ordinary.txt", Access::Allow),
        ("/workspace/review.txt", Access::Ask),
        ("/outside/review.txt", Access::Ask),
    ] {
        let path = Path::new(path);
        assert!(rules.file_changes(cwd, path, path, true) == expected);
    }
}

#[tokio::test]
async fn dont_ask_honors_grants_but_never_overrides_ask_deny_or_workspace_trust() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path().canonicalize().unwrap();
    let mut rules = PermissionRules::default();
    let user = json!({"permissions":{
        "defaultMode":"dontAsk",
        "allow":["Edit(./granted.txt)","Edit(./asked.txt)","Edit(./denied.txt)"],
    }});
    let project = json!({"permissions":{
        "allow":["Edit(./project-only.txt)"],
        "ask":["Edit(./asked.txt)"],
        "deny":["Edit(./denied.txt)"],
    }});
    rules
        .add_settings(&cwd, &cwd, false, user.as_object().unwrap())
        .unwrap();
    rules
        .add_settings(&cwd, &cwd, true, project.as_object().unwrap())
        .unwrap();
    let tools = default_tools_with_permissions(
        PermissionMode::WorkspaceWrite,
        |_| panic!("dontAsk must not prompt"),
        ProtectedPaths::default(),
        Arc::new(rules),
    );
    let write = tools
        .iter()
        .find(|tool| tool.spec().name == "write")
        .unwrap();
    let cx = ToolContext { cwd: cwd.clone() };
    for (name, allowed) in [
        ("granted.txt", true),
        ("asked.txt", false),
        ("denied.txt", false),
        ("unlisted.txt", false),
        ("project-only.txt", false),
    ] {
        let result = write.run(json!({"path":name,"content":"saved"}), &cx).await;
        assert_eq!(result.is_error, !allowed, "{name}: {}", result.content);
        assert_eq!(cwd.join(name).is_file(), allowed, "{name}");
    }
}

#[tokio::test]
async fn asks_use_terminal_approval_and_deny_in_unattended_mode() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path().canonicalize().unwrap();
    fs::write(cwd.join("note"), "ask before reading").unwrap();
    let mut rules = PermissionRules::default();
    let settings = json!({"permissions":{"ask":["Read(note)"]}});
    rules
        .add_settings(&cwd, &cwd, true, settings.as_object().unwrap())
        .unwrap();
    let rules = Arc::new(rules);
    let cx = ToolContext { cwd: cwd.clone() };
    for (approve, denied) in [
        ((|_| true) as Approval, false),
        ((|_| false) as Approval, true),
    ] {
        let tools = crate::read_tools_with_permissions(rules.clone(), approve);
        let read = tools
            .iter()
            .find(|tool| tool.spec().name == "read")
            .unwrap();
        assert_eq!(read.run(json!({"path":"note"}), &cx).await.is_error, denied);
    }
}

#[tokio::test]
async fn workflow_rules_match_saved_names_and_ask_for_the_first_auto_launch() {
    let workspace = crate::tempdir().unwrap();
    let cwd = workspace.path();
    let mut rules = PermissionRules::default();
    rules
        .add_settings(
            cwd,
            cwd,
            false,
            json!({"permissions":{"allow":["Workflow(deploy)"],"deny":["Workflow(nuke)"]}})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    let input = Value::Null;
    let check = |saved: Option<&'static str>,
                 same: Vec<String>,
                 approve: crate::Approval,
                 launch: (bool, bool)| {
        let rules = &rules;
        let input = &input;
        async move {
            rules
                .authorize_workflow(saved, &same, approve, input, launch)
                .await
                .ok()
        }
    };
    assert_eq!(
        check(Some("deploy"), vec![], |_| false, (false, true)).await,
        Some(false)
    );
    assert_eq!(check(None, vec![], |_| false, (false, true)).await, None);
    assert_eq!(
        check(None, vec![], |_| true, (false, true)).await,
        Some(false)
    );
    assert_eq!(
        check(Some("nuke"), vec![], |_| true, (false, true)).await,
        None
    );
    assert_eq!(
        check(None, vec!["nuke".into()], |_| true, (false, true)).await,
        None
    );

    rules.set_mode(Some(ClaudePermissionMode::Auto)).unwrap();
    let check = |approve: crate::Approval, launch: (bool, bool)| {
        let rules = &rules;
        let input = &input;
        async move {
            rules
                .authorize_workflow(None, &[], approve, input, launch)
                .await
                .ok()
        }
    };
    assert_eq!(check(|_| true, (false, true)).await, Some(true));
    assert_eq!(check(|_| false, (false, true)).await, None);
    assert_eq!(check(|_| unreachable!(), (true, true)).await, Some(false));
    assert_eq!(check(|_| false, (false, false)).await, None);
    let reviewed = crate::approval::with_permission_prompt(
        |_, _, phase| {
            assert_eq!(phase, crate::PermissionPhase::AutoReview);
            Box::pin(async { Ok(None) })
        },
        check(|_| false, (false, false)),
    )
    .await;
    assert_eq!(reviewed, Some(false));
    let blocked = crate::approval::with_permission_prompt(
        |_, _, _| Box::pin(async { Err("blocked by the classifier".into()) }),
        check(|_| true, (false, false)),
    )
    .await;
    assert_eq!(blocked, None);

    rules.set_mode(Some(ClaudePermissionMode::Plan)).unwrap();
    let in_plan =
        crate::hooks::with_tool_approval("Workflow".into(), check(|_| false, (false, true))).await;
    assert_eq!(in_plan, None);
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    let approved =
        crate::hooks::with_tool_approval("Workflow".into(), check(|_| false, (false, true))).await;
    assert_eq!(approved, Some(false));

    let outside = crate::tempdir().unwrap();
    assert!(rules.permits_read_without_prompt(cwd, &cwd.join("inside.js")));
    assert!(!rules.permits_read_without_prompt(cwd, &outside.path().join("w.js")));
}
