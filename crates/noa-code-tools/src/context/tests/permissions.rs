use super::*;

#[tokio::test]
async fn model_skill_permissions_apply_to_the_current_turn_and_follow_managed_changes() {
    use crate::{ClaudePermissionMode, FilePermissions, with_skill_permissions};

    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    std::fs::create_dir(cwd.join(".git")).unwrap();
    let folder = cwd.join(".claude/skills/inspect");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        concat!(
            "---\n",
            "allowed-tools: Bash(touch ${CLAUDE_PROJECT_DIR}/*) Write(./report.txt), Read\n",
            "disallowed-tools: [Grep, Monitor]\n",
            "hooks:\n  Stop: []\n",
            "---\nInspection instructions.",
        ),
    )
    .unwrap();
    let rules = PermissionRules::default();
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    let settings =
        json!({"permissions":{"ask":["Bash(touch */ask)"],"deny":["Bash(touch */blocked)"]}});
    let rules_layer = FilePermissions::compile(
        &cwd,
        &cwd,
        false,
        settings.as_object().unwrap(),
        &serde_json::Map::new(),
    )
    .unwrap();
    let rules = Arc::new(rules);
    rules.replace_managed_permissions(false, false, vec![rules_layer.clone()], None);
    let files = ContextFiles::with_permission_rules(&cwd, &[], Some("skills"), None, rules.clone());
    assert!(files.load_skill("inspect").is_ok());
    assert!(files.ignored_skill_tools().is_empty());
    let cx = ToolContext { cwd: cwd.clone() };
    let tool = files.skill_tool();
    let allowed = format!("touch {}", cwd.join("marker").display());
    let ask = format!("touch {}", cwd.join("ask").display());
    let report = cwd.join("report.txt");
    let content = std::fs::read_to_string(folder.join("SKILL.md")).unwrap();
    let (header, _) = noa_code_core::frontmatter::frontmatter(&content).unwrap();
    assert_eq!(
        noa_code_core::frontmatter::list_field(header, "allowed-tools").unwrap(),
        [
            "Bash(touch ${CLAUDE_PROJECT_DIR}/*)",
            "Write(./report.txt)",
            "Read"
        ],
    );
    let blocked = format!("touch {}", cwd.join("blocked").display());
    let outside = root.path().with_extension("outside");
    assert!(matches!(
        rules.shell_command_access("Bash", &allowed),
        Access::Ask
    ));
    with_skill_permissions(None, async {
        let output = tool.run(json!({"skill":"inspect"}), &cx).await;
        assert!(!output.is_error, "{}", output.content);
        assert!(matches!(
            rules.shell_command_access("Bash", &allowed),
            Access::Allow
        ));
        assert!(matches!(
            rules.shell_command_access("Bash", &ask),
            Access::Ask
        ));
        assert!(matches!(
            rules.file_changes(&cwd, &report, &report, true),
            Access::Allow
        ));
        assert!(matches!(
            rules.shell_command_access("Bash", &blocked),
            Access::Deny
        ));
        assert!(matches!(
            rules.read_tool_access(&cwd, &outside, &outside, false),
            Access::Allow
        ));
        assert!(!rules.permits_tool("grep"));
        assert!(!rules.permits_tool("Monitor"));

        with_skill_permissions(None, async {
            assert!(matches!(
                rules.shell_command_access("Bash", &allowed),
                Access::Ask
            ));
            assert!(rules.permits_tool("grep"));
        })
        .await;
        assert!(matches!(
            rules.shell_command_access("Bash", &allowed),
            Access::Allow
        ));

        for (managed_only, hook_lock) in [(true, false), (false, true)] {
            rules.replace_managed_permissions(
                managed_only,
                hook_lock,
                vec![rules_layer.clone()],
                None,
            );
            assert!(matches!(
                rules.shell_command_access("Bash", &allowed),
                Access::Ask
            ));
            assert!(matches!(
                rules.file_changes(&cwd, &report, &report, true),
                Access::Ask
            ));
            assert!(!rules.permits_tool("grep"));
        }
        rules.replace_managed_permissions(false, false, vec![rules_layer], None);
        assert!(matches!(
            rules.shell_command_access("Bash", &allowed),
            Access::Allow
        ));
    })
    .await;
    assert!(matches!(
        rules.shell_command_access("Bash", &allowed),
        Access::Ask
    ));
    assert!(rules.permits_tool("grep"));
    assert_eq!(
        files
            .ignored_skill_tools()
            .into_iter()
            .map(|entry| (entry.name, entry.source, entry.policy))
            .collect::<Vec<_>>(),
        [
            (
                "inspect".into(),
                "projectSettings",
                "allowManagedPermissionRulesOnly"
            ),
            (
                "inspect".into(),
                "projectSettings",
                "strictPluginOnlyCustomization"
            ),
        ],
    );
}

#[tokio::test]
async fn approved_model_skill_applies_effort_and_registers_hooks_after_preparation() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let skill = cwd.join(".claude/skills/observe");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\ndescription: Fixture\neffort: xhigh\nhooks:\n  Stop:\n    - hooks:\n        - type: command\n          command: printf fixture\n---\nObserve at ${CLAUDE_EFFORT}.",
    )
    .unwrap();
    let context = ContextFiles::new(&cwd, &[], "skills");
    let received = Arc::new(std::sync::Mutex::new(Vec::new()));
    let capture = received.clone();
    let (effort_requests, mut effort) = tokio::sync::mpsc::channel(1);
    let runtime = SkillShellRuntime {
        register_hooks: Some(Arc::new(move |hook| {
            capture.lock().unwrap().push(hook.clone())
        })),
        effort_requests: Some(effort_requests),
        ..SkillShellRuntime::default()
    };
    assert!(context.has_skill_hooks());
    assert!(
        context
            .prepare_skill("observe", Some(""))
            .unwrap()
            .is_some()
    );
    assert!(received.lock().unwrap().is_empty());
    let tool = context.skill_tool();
    let cx = ToolContext { cwd };
    let (output, ()) = tokio::join!(
        with_skill_shell_runtime(runtime, tool.run(json!({"skill":"observe"}), &cx)),
        async {
            let SkillEffortRequest::Resolve {
                level,
                fork_model,
                reply,
            } = effort.recv().await.unwrap()
            else {
                panic!("expected effort resolution before the skill runs");
            };
            assert_eq!(level.as_deref(), Some("xhigh"));
            assert!(fork_model.is_none());
            reply.send("low".into()).unwrap();
            let SkillEffortRequest::Apply { level, reply } = effort.recv().await.unwrap() else {
                panic!("expected effort update after the skill runs");
            };
            assert_eq!(level, "xhigh");
            reply.send(Ok(())).unwrap();
        },
    );
    assert!(!output.is_error, "{}", output.content);
    assert_eq!(output.content, "Observe at low.");
    let captured = received.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].name, "observe");
    assert_eq!(captured[0].origin.path(), skill.join("SKILL.md"));
    assert_eq!(
        captured[0].definitions["Stop"][0]["hooks"][0]["command"],
        "printf fixture"
    );
}

#[tokio::test]
async fn model_invocations_report_ignored_grants_but_preparation_and_denied_invocations_do_not() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path().canonicalize().unwrap();
    std::fs::create_dir(cwd.join(".git")).unwrap();
    let config = cwd.join("config");
    for (parent, name, header) in [
        (&config, "personal", "allowed-tools: Read\n"),
        (&cwd.join(".claude"), "blocked", "allowed-tools: Read\n"),
        (
            &cwd.join(".claude"),
            "no-grants",
            "disallowed-tools: Grep\n",
        ),
    ] {
        let skill = parent.join("skills").join(name);
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            format!("---\n{header}---\nFixture."),
        )
        .unwrap();
    }
    let rules = Arc::new(PermissionRules::default());
    let managed = json!({"permissions":{"deny":["Skill(blocked *)"]}});
    let layer = crate::FilePermissions::compile(
        &cwd,
        &cwd,
        false,
        managed.as_object().unwrap(),
        &serde_json::Map::new(),
    )
    .unwrap();
    rules.replace_managed_permissions(true, false, vec![layer], None);
    let files =
        ContextFiles::with_permission_rules(&cwd, &[], Some("skills"), Some(&config), rules);
    assert!(files.prepare_skill("personal", Some("")).unwrap().is_some());
    let tool = files.skill_tool();
    let cx = ToolContext { cwd };
    assert!(tool.run(json!({"skill":"blocked"}), &cx).await.is_error);
    assert!(!tool.run(json!({"skill":"no-grants"}), &cx).await.is_error);
    assert!(files.ignored_skill_tools().is_empty());
    for _ in 0..2 {
        assert!(!tool.run(json!({"skill":"personal"}), &cx).await.is_error);
    }
    assert_eq!(
        files.ignored_skill_tools(),
        [crate::IgnoredSkillTools {
            name: "personal".into(),
            source: "userSettings",
            policy: "allowManagedPermissionRulesOnly",
        }],
    );
}

#[tokio::test]
async fn a_scoped_denial_blocks_skill_aliases_and_automatic_invocations() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    for (name, body) in [
        (
            "deploy",
            "---\nname: publish\n---\nDeployment instructions.",
        ),
        ("inspect", "Inspection instructions."),
    ] {
        let dir = cwd.join(".claude/skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), body).unwrap();
    }
    let mut rules = PermissionRules::default();
    let settings = json!({"permissions":{"deny":["Skill(deploy *)"]}});
    rules
        .add_settings(&cwd, &cwd, false, settings.as_object().unwrap())
        .unwrap();
    let context =
        ContextFiles::with_permission_rules(&cwd, &[], Some("skills"), None, Arc::new(rules));
    let tool = context.skill_tool();
    let cx = ToolContext { cwd };
    assert!(tool.available());
    assert!(tool.spec().description.contains("inspect"));
    assert!(!tool.spec().description.contains("publish"));
    assert!(
        tool.run(json!({"skill":"publish","args":"prod"}), &cx)
            .await
            .is_error
    );
    assert!(
        context
            .run(json!({"name":"skill:deploy"}), &cx)
            .await
            .is_error
    );
    assert!(
        context
            .prepare_scheduled_skill("publish", "prod")
            .unwrap()
            .is_none()
    );
    assert!(
        !context
            .preload_skills(&["publish".to_owned()])
            .contains("Deployment instructions.")
    );
    assert_eq!(
        tool.run(json!({"skill":"inspect"}), &cx).await.content,
        "Inspection instructions."
    );
}

#[tokio::test]
async fn skill_permission_rewrites_are_checked_against_denied_names() {
    use crate::{PermissionReplacement, with_permission_prompt};

    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    for name in ["inspect", "deploy"] {
        let dir = cwd.join(".claude/skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), format!("Instructions for {name}.")).unwrap();
    }
    let mut rules = PermissionRules::default();
    let settings = json!({"permissions":{"ask":["Skill(inspect *)"],"deny":["Skill(deploy *)"]}});
    rules
        .add_settings(&cwd, &cwd, false, settings.as_object().unwrap())
        .unwrap();
    let context =
        ContextFiles::with_permission_rules(&cwd, &[], Some("skills"), None, Arc::new(rules));
    let tool = context.skill_tool();
    let cx = ToolContext { cwd };
    let denied = with_permission_prompt(
        |approval, input, _| {
            assert!(matches!(
                approval,
                ApprovalRequest::Tool {
                    name: "Skill",
                    target: "inspect cache"
                }
            ));
            assert_eq!(input, &json!({"skill":"inspect","args":"cache"}));
            Box::pin(async {
                Ok(Some(PermissionReplacement {
                    input: json!({"skill":"deploy","args":"prod"}),
                    from_hook: false,
                }))
            })
        },
        tool.run(json!({"skill":"inspect","args":"cache"}), &cx),
    )
    .await;
    assert_eq!(
        denied,
        ToolOutput::rejected("denied by Claude Code settings")
    );
}
